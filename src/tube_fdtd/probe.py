"""Streaming, cell-centered point phasors on the Yee lattice."""

import cmath
import math
import operator
from numbers import Real

import numpy as np


def _integer(value):
    if isinstance(value, (bool, np.bool_)):
        raise TypeError("Expected an integer, not a boolean")
    return operator.index(value)


def _stencils(index, shape):
    """Coordinates for the four parallel edges and two faces per component."""
    edges, faces = [], []
    for axis in range(3):
        def shifted(*axes):
            point = list(index)
            for a in axes:
                point[a] = (point[a] + 1) % shape[a]
            return (axis, *point)

        b, c = (axis + 1) % 3, (axis + 2) % 3
        edges.append([shifted(), shifted(b), shifted(c), shifted(b, c)])
        faces.append([shifted(), shifted(axis)])
    # Advanced indices are four (3, N) arrays for component, x, y and z.
    return np.moveaxis(edges, -1, 0), np.moveaxis(faces, -1, 0)


class PointPhasor:
    """Accumulate real E and Z0 H at a cell center. Only periodic axes wrap.

    Call sample once per consecutive solver step. For fields with time
    convention Re(F exp(-i omega t)), result returns 2/N sum(u exp(i omega t)).
    The rectangular window uses absolute solver time and H lags E by dt/2.
    Off-bin tones and transients can leak into the estimate. These are field
    amplitudes, with no source normalization or power decomposition.
    """

    def __init__(self, grid, index, frequency_hz):
        self._grid = grid
        shape = tuple(_integer(n) for n in grid.shape)
        self.index = tuple(_integer(i) for i in index)
        if len(shape) != 3 or len(self.index) != 3:
            raise ValueError("Expected three spatial axes")
        if any(i < 0 or i >= n for i, n in zip(self.index, shape)):
            raise ValueError("Probe index outside the grid")
        if not math.isfinite(grid.dt) or grid.dt <= 0:
            raise ValueError("Time step must be positive and finite")
        if isinstance(frequency_hz, (bool, np.bool_)) or not isinstance(frequency_hz, Real):
            raise TypeError("Expected a real frequency in Hz")
        self.frequency_hz = float(frequency_hz)
        if not 0 < self.frequency_hz < 0.5 / grid.dt:
            raise ValueError("Frequency must be strictly between DC and Nyquist")
        self._angle = math.tau * self.frequency_hz * grid.dt
        self._half_step = cmath.exp(-0.5j * self._angle)
        self._shape = (3, *shape)
        self._next = None
        self.count = 0

    def sample(self, solver):
        """Gather only the local stencil, keeping both sums on the backend."""
        step = _integer(solver.steps)
        if step < 0 or (self._next is not None and step != self._next):
            raise ValueError("Probe requires consecutive steps without repeats")
        if solver.grid is not self._grid:
            raise ValueError("Probe and solver must share one grid")
        xp = solver.xp
        for field in (solver.e, solver.h):
            if not isinstance(field, xp.ndarray) or field.shape != self._shape:
                raise ValueError("Expected backend fields with shape (3, nx, ny, nz)")
            if field.dtype.kind != "f":
                raise TypeError("PointPhasor requires real floating-point fields")
        if not self.count:
            pml = getattr(solver, "pml", None)
            if pml is not None and any(m and i == n-1 for m, i, n in
                                       zip(pml.cells, self.index, solver.grid.shape)):
                raise ValueError("probe stencil crosses a nonperiodic boundary")
            self._xp = xp
            self._solver = solver
            edges, faces = _stencils(self.index, self._shape[1:])
            self._edges = tuple(xp.asarray(a) for a in edges)
            self._faces = tuple(xp.asarray(a) for a in faces)
            self._e = xp.zeros(3, dtype=xp.complex128)
            self._h = xp.zeros(3, dtype=xp.complex128)
        elif self._solver is not solver or self._xp is not xp:
            raise ValueError("Cannot mix solvers or backends in one phasor")

        phase = cmath.exp(1j * self._angle * step)
        e = solver.e[self._edges].mean(axis=1, dtype=xp.float64)
        h = solver.h[self._faces].mean(axis=1, dtype=xp.float64)
        self._e += e * phase
        self._h += h * (phase * self._half_step)
        self.count += 1
        self._next = step + 1

    def result(self):
        """Return independent NumPy complex128 vectors (E, Z0 H)."""
        if not self.count:
            raise ValueError("Probe has no samples")
        to_host = np.asarray if self._xp is np else self._xp.asnumpy
        scale = 2.0 / self.count
        return to_host(self._e) * scale, to_host(self._h) * scale
