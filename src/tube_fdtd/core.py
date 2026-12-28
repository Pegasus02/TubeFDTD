"""Leapfrog stepping on a rectilinear Yee grid in SI."""
from dataclasses import dataclass, field
from math import hypot
from operator import index

import numpy as np

C0 = 299_792_458.0


def _widths(values):
    raw = np.asarray(values)
    if raw.ndim != 1 or not raw.size or raw.dtype.kind not in "iuf":
        raise ValueError("each axis needs a nonempty vector of real cell widths in metres")
    out = raw.astype(np.float64, copy=True)
    if not np.isfinite(out).all() or np.any(out <= 0):
        raise ValueError("cell widths must be positive and finite")
    out.setflags(write=False)
    return out


@dataclass(frozen=True, eq=False)
class Grid:
    """dx, dy, dz give widths, including the last cell before periodic wrap.

    The time step uses the smallest spacing in each direction at vacuum
    wave speed. Materials must have relative permittivity of at least one.
    """

    dx: np.ndarray
    dy: np.ndarray
    dz: np.ndarray
    courant: float = 0.9
    x_order: int = field(default=2, kw_only=True)
    x_closure: str = field(default="legacy", kw_only=True)

    def __post_init__(self):
        for name in ("dx", "dy", "dz"):
            object.__setattr__(self, name, _widths(getattr(self, name)))
        if index(self.x_order) not in (2, 4):
            raise ValueError("x_order must be 2 or 4")
        if self.x_closure not in ("legacy", "consistent", "cut") or (
                self.x_order == 2 and self.x_closure != "legacy"):
            raise ValueError("consistent and cut closures require x_order=4")
        if isinstance(self.courant, (bool, np.bool_)) or not 0 < self.courant < 1:
            raise ValueError("courant must be strictly between zero and one")
        if not np.isfinite(self.dt) or self.dt <= 0:
            raise ValueError("grid scales do not give a representable time step")

    @property
    def widths(self):
        return self.dx, self.dy, self.dz

    @property
    def shape(self):
        return tuple(a.size for a in self.widths)

    @property
    def dt(self):
        gain = 7/6 if self.x_order == 4 else 1.
        return self.courant / (C0 * hypot(gain / float(self.dx.min()),
                                         1. / float(self.dy.min()), 1. / float(self.dz.min())))

    def x_strength(self, ix):
        """Relative cubic correction on a uniform source or port plateau."""
        if self.x_order == 2:
            return 0.
        if self.x_closure == "legacy":
            return 1.
        return float((self.dx.min()/self.dx[ix])**2)

    def x_bonds(self, absorbing):
        """Left and right weights of a primal-volume symmetric filter.

        On nonuniform grids the consistent filter adds a flux difference
        with common coefficient min(dx)^2/24. A linear H has constant flux.
        The cut variant disables only cross-spacing fluxes for diagnostics.
        Preserve the original scalar array and operation order for legacy.
        """
        if self.x_order == 2:
            return None
        h = self.dx
        same = h == np.roll(h, 1)
        if self.x_closure == "legacy":
            b = np.where(same, 1/24, 0.)
        else:
            # Scale by the minimum width before rounding the weights.
            b = (h.min()/((h+np.roll(h, 1))/2))/24
            if self.x_closure == "cut":
                b[~same] = 0.
        if absorbing:
            b[[0, -1]] = 0.
            b[:2] = 0.
        if self.x_closure == "legacy":
            return b
        return np.stack((b, np.roll(b, -1)))*(h.min()/h)

    def metrics(self):
        cdt = C0 * self.dt
        return (tuple(cdt / w for w in self.widths),
                tuple(2 * cdt / (w + np.roll(w, 1)) for w in self.widths))


class _NumpyStepper:
    def __init__(self, e, h, inv_eps, forward, backward, *, layers=None, bonds=None):
        self.e, self.h, self.inv_eps = e, h, inv_eps
        self.bonds = None if bonds is None else bonds[..., None, None]
        self.stretch = None
        if layers is not None:
            from .pml import NumpyStretch
            self.stretch = [NumpyStretch(e.shape[1:], table) for table in layers]

        def reshape(metrics):
            return tuple(a.reshape(tuple(-1 if j == k else 1 for j in range(3)))
                         for k, a in enumerate(metrics))
        self.forward, self.backward = reshape(forward), reshape(backward)

    def _filter(self, v):
        if self.bonds.ndim == 4:
            left, right = self.bonds
            return v + (left*(v-np.roll(v, 1, axis=0)) +
                        right*(v-np.roll(v, -1, axis=0)))
        flux = self.bonds * (v - np.roll(v, 1, axis=0))
        return v + (flux - np.roll(flux, -1, axis=0))

    def _difference(self, u, axis, forward, slot):
        wide = axis == 0 and self.bonds is not None
        if wide and not forward:
            u = self._filter(u)
        neighbor = np.roll(u, -1 if forward else 1, axis=axis)
        stretch = self.stretch[0 if forward else 1] if self.stretch else None
        active = stretch is not None and axis in stretch.slabs
        if active:
            neighbor[(slice(None),)*axis + (-1 if forward else 0,)] = 0
        delta = ((neighbor - u) * self.forward[axis] if forward else
                 (u - neighbor) * self.backward[axis])
        if wide and forward:
            delta = self._filter(delta)
        if active:
            stretch.apply(delta, axis, slot)
        return delta

    def _curl(self, field, i, forward):
        j, k = (i + 1) % 3, (i + 2) % 3
        return (self._difference(field[k], j, forward, 0)
                - self._difference(field[j], k, forward, 1))

    def update_h(self):
        for i in range(3):
            self.h[i] -= self._curl(self.e, i, True)

    def update_e(self):
        for i in range(3):
            self.e[i] += self.inv_eps[i] * self._curl(self.h, i, False)


class Solver:
    """Real E and Z0 H on a nonmagnetic grid, periodic unless pml is set.

    At step n, e is at n*dt and h at (n-1/2)*dt. Set initial fields in place
    with solver.e[...] and solver.h[...]. eps_r is a scalar, a shared array at
    the three E indices or separate diagonal values sampled on the E edges.
    CUDA uses the current device and stream. Call synchronize before timing.
    """

    def __init__(self, grid, eps_r=1.0, *, backend="numpy", dtype=None, pml=None,
                 optimized=False, interface=None, cuda_block=None):
        if backend not in ("numpy", "cuda"):
            raise ValueError("backend must be numpy or cuda")
        if cuda_block is not None and backend != "cuda":
            raise ValueError("cuda_block requires the CUDA backend")
        if dtype is None:
            dtype = np.float32 if backend == "cuda" else np.float64
        dtype = np.dtype(dtype)
        if dtype not in (np.dtype(np.float32), np.dtype(np.float64)):
            raise TypeError("only float32 or float64 are supported")
        if backend == "cuda" and dtype != np.float32:
            raise TypeError("the CUDA kernel requires float32")

        shape = (3, *grid.shape)
        eps = np.asarray(eps_r)
        if eps.shape not in [(), grid.shape, shape] or eps.dtype.kind not in "iuf":
            raise ValueError("eps_r must be real with scalar, grid or (3,*grid) shape")
        if not np.isfinite(eps).all() or eps.min() < 1 or eps.max() > np.finfo(dtype).max:
            raise ValueError("require finite, representable eps_r >= 1")

        xp, stepper = np, _NumpyStepper
        if backend == "cuda":
            try:
                import cupy as xp
            except ImportError as exc:
                raise RuntimeError("CUDA backend requires CuPy and a compatible CUDA runtime") from exc
            from .cuda import CudaStepper
            stepper = CudaStepper
        self.xp, self.backend, self.grid = xp, backend, grid
        self.steps = 0
        self.pml = pml
        layers = None if pml is None else pml.coefficients(grid, xp, dtype)
        self._e = xp.zeros(shape, dtype=dtype)
        self._h = xp.zeros_like(self._e)
        # Collapse only an explicitly broadcast x dimension. Never infer
        # longitudinal invariance from a few samples of a curved material.
        compact = (backend == "cuda" and optimized and shape[1] > 1 and eps.shape == shape
                   and eps.strides[1] == 0 and interface is None)
        if compact:
            plane = np.ascontiguousarray(np.reciprocal(eps[:, :1], dtype=dtype))
            inv = xp.broadcast_to(xp.asarray(plane), shape)
        else:
            inv = xp.empty_like(self._e)
            inv[...] = xp.asarray(np.reciprocal(eps, dtype=dtype))
        forward, backward = grid.metrics()
        if pml is not None:
            for i, m in enumerate(pml.cells):
                if m:
                    backward[i][0] = forward[i][0]  # same-width exterior ghost
        metrics = [tuple(xp.asarray(a, dtype=dtype) for a in group)
                   for group in (forward, backward)]
        bonds = grid.x_bonds(pml is not None and pml.cells[0])
        if bonds is not None:
            bonds = xp.asarray(bonds, dtype=dtype)
        opts = (dict(optimized=optimized, compact=compact, block=cuda_block)
                if backend == "cuda" else {})
        self._stepper = stepper(self._e, self._h, inv, *metrics, layers=layers, bonds=bonds, **opts)
        self._inv_eps = inv
        self._interface = interface.bind(self) if interface is not None else None

    @property
    def e(self):
        return self._e

    @property
    def h(self):
        return self._h

    def step(self, n=1, *, source=None, monitors=()):
        """Advance n steps. Inject after each half update, record after both."""
        if isinstance(n, (bool, np.bool_)) or index(n) < 0:
            raise ValueError("step count must be a nonnegative integer")
        monitors = tuple(monitors)
        if source is not None:
            source.bind(self)
        for _ in range(n):
            self._stepper.update_h()
            if source is not None:
                source.add_h(self)
            if self._interface is not None:
                self._interface.begin()
            self._stepper.update_e()
            if self._interface is not None:
                self._interface.finish()
            if source is not None:
                source.add_e(self)
            self.steps += 1
            for monitor in monitors:
                monitor.sample(self)

    def synchronize(self):
        if self.backend == "cuda":
            self.xp.cuda.get_current_stream().synchronize()
