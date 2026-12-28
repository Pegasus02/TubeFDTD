"""Unsplit convolutional PML with kappa=1 on a rectilinear grid."""

from dataclasses import dataclass
from operator import index

import numpy as np

from .core import C0


@dataclass(frozen=True)
class PML:
    """Symmetric layer cell counts per axis, included in the supplied grid.

    An axis with zero layers stays periodic. The exterior has zero ghost
    fields. The polynomial rate targets an ideal *amplitude* reflection at
    normal incidence in vacuum. It is not a bound on numerical reflection.
    alpha_hz is the maximum frequency shift in cycles/s at the inner edge.
    """

    cells: tuple = (24, 24, 24)
    order: int = 3
    target: float = 1e-9
    alpha_hz: float = 2e12

    def __post_init__(self):
        cells = tuple(self.cells)
        if (len(cells) != 3 or not any(cells)
                or any(isinstance(n, (bool, np.bool_)) or index(n) < 0 for n in cells)):
            raise ValueError("expected nonnegative x,y,z layer counts, at least one active")
        object.__setattr__(self, "cells", cells)
        if (index(self.order) < 1 or not 0 < self.target < 1
                or not np.isfinite(self.alpha_hz) or self.alpha_hz < 0):
            raise ValueError("invalid PML profile")

    def coefficients(self, grid, xp, dtype):
        """Return paired H,E tables. Each axis stores [b,c] on both slabs."""
        groups = [[], []]
        for w, m in zip(grid.widths, self.cells):
            if 2 * m >= len(w):
                raise ValueError("PML must leave at least one interior cell")
            for table, offset in zip(groups, (0.5, 0.0)):
                coeff = np.empty((2, 2*m))
                if m:
                    for side, d in enumerate((w[:m], w[-m:])):
                        length = d.sum()
                        depth = (d.cumsum() - (1-offset)*d) / length
                        if side == 0:
                            depth = 1 - depth
                        depth = np.clip(depth, 0, 1)
                        rate = -(self.order+1)*C0*np.log(self.target)/(2*length)
                        sigma = rate * depth**self.order
                        total = sigma + 2*np.pi*self.alpha_hz*(1-depth)
                        db = np.expm1(-total*grid.dt)
                        c = np.divide(sigma*db, total, out=np.zeros_like(db), where=total > 0)
                        coeff[:, side*m:(side+1)*m] = (db + 1, c)
                table.append(xp.asarray(coeff, dtype=dtype))
        return groups


class NumpyStretch:
    """Store only the two transverse derivatives per absorbing face."""

    def __init__(self, shape, table):
        self.slabs = {}
        for axis, coeff in enumerate(table):
            m = coeff.shape[1] // 2
            if not m:
                continue
            size = list(shape)
            size[axis] = 2*m
            broadcast = [1]*3
            broadcast[axis] = 2*m
            self.slabs[axis] = (np.zeros((2, *size), dtype=coeff.dtype),
                                *coeff.reshape(2, *broadcast))

    def apply(self, delta, axis, slot):
        history, b, c = self.slabs[axis]
        psi = history[slot]
        m = psi.shape[axis] // 2
        for s in (slice(None, m), slice(-m, None)):
            slab = (slice(None),)*axis + (s,)
            psi[slab] *= b[slab]
            psi[slab] += c[slab] * delta[slab]
            delta[slab] += psi[slab]
