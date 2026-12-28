"""Pulse spectra and power observables on nonuniform Yee grids.

Fields use Re(F exp(-i omega t)). Integrals use a rectangular window, dt
weights and each field's own time origin. Divide by an incident spectrum
from the same window and reference convention for calibrated amplitudes.
"""

import numpy as np

from .probe import _integer

Z0 = 376.730313668  # Ohm, the solver stores Z0 H


def _region(grid, region):
    """Reject clipping or wrapping a collocation stencil at the far edge."""
    region = tuple(region)
    if len(region) != 3 or not all(isinstance(s, slice) for s in region):
        raise ValueError("expected three slices of cell indices")
    out = []
    for s, n in zip(region, grid.shape):
        a = 0 if s.start is None else _integer(s.start)
        b = n if s.stop is None else _integer(s.stop)
        stride = 1 if s.step is None else _integer(s.step)
        if stride <= 0 or not 0 <= a < b <= n:
            raise ValueError("empty, reversed or out-of-grid region")
        if n > 1 and range(a, b, stride)[-1] >= n - 1:
            raise ValueError("cell centers need an upper neighbor")
        out.append(slice(a, b, stride))
    return tuple(out)


def _vector(value, shape=None):
    v = np.atleast_1d(np.asarray(value))
    if (v.ndim != 1 or not v.size or v.dtype.kind not in "iufc"
            or not np.isfinite(v).all() or (shape is not None and v.shape != shape)):
        raise ValueError("expected finite, matching spectral vectors")
    return v


def _denominator(value, shape=None, *, positive=False):
    v = _vector(value, shape)
    if positive and (np.iscomplexobj(v) or np.any(v <= 0)):
        raise ValueError("require real, positive power")
    # Relative to this spectrum only. Absolute SI magnitudes depend on pulse length.
    if np.any(abs(v) <= 1e-12 * abs(v).max()):
        raise ValueError("zero or unresolved spectral denominator")
    return v


def scattering(incident, reflected, transmitted):
    """Return t, r, |t|², |r|² for power-normalized waves in the same gauge."""
    a = _denominator(incident)
    t = _vector(transmitted, a.shape) / a
    r = _vector(reflected, a.shape) / a
    return t, r, abs(t)**2, abs(r)**2


def relative(t, t_bare):
    """Complex and power through ratios against a matched bare run."""
    b = _denominator(t_bare)
    ratio = _vector(t, b.shape) / b
    return ratio, abs(ratio)**2


class Spectrum:
    """Common cell-center E,H spectra for a region of three positive slices.

    Select a plane by slice(i, i+1) on its normal axis. Strides >1 are for
    field export only. A one-cell axis is treated as spatially invariant.
    """

    def __init__(self, grid, region, frequencies_hz):
        self.grid = grid
        self.region = _region(grid, region)
        f = _vector(frequencies_hz)
        if np.iscomplexobj(f) or not np.all((0 < f) & (f < 0.5 / grid.dt)):
            raise ValueError("frequencies must lie strictly between DC and Nyquist")
        self.frequencies_hz = f.astype(np.float64)
        self.frequencies_hz.setflags(write=False)
        self.shape = tuple(len(range(s.start, s.stop, s.step)) for s in self.region)
        self.count = 0
        self.first_step = None

    def coordinates(self, origin):
        """Cell-center coordinates in m given the grid's low corner."""
        origin = _vector(origin, (3,))
        if np.iscomplexobj(origin):
            raise ValueError("expected real origin")
        return tuple((o + np.r_[0., np.cumsum(w[:-1])] + 0.5*w)[s]
                     for o, w, s in zip(origin, self.grid.widths, self.region))

    def _shift(self, *axes):
        return tuple(slice(s.start + 1, s.stop + 1, s.step)
                     if i in axes and n > 1 else s
                     for i, (s, n) in enumerate(zip(self.region, self.grid.shape)))

    def sample(self, solver):
        """Accumulate one step, without copying field data off the backend."""
        step = _integer(solver.steps)
        xp = solver.xp
        if step < 0 or solver.grid is not self.grid:
            raise ValueError("expected nonnegative time and matching grid")
        if not self.count:
            self._solver = solver
            self.first_step = step
            self._angle = xp.asarray(2j * np.pi * self.frequencies_hz * self.grid.dt)
            self._half = xp.exp(-0.5 * self._angle)
            self._e = xp.zeros((self.frequencies_hz.size, 3, *self.shape), xp.complex128)
            self._h = xp.zeros_like(self._e)
        if solver is not self._solver or step != self.first_step + self.count:
            raise ValueError("expected consecutive steps from the same solver")
        phase = xp.exp(step * self._angle) * self.grid.dt
        we = (phase * 0.25)[:, None, None, None]
        wh = (phase * self._half * (0.5 / Z0))[:, None, None, None]
        for i in range(3):
            j, k = (i + 1) % 3, (i + 2) % 3
            e, h = solver.e[i], solver.h[i]
            edges = e[self.region] + e[self._shift(j)] + e[self._shift(k)] + e[self._shift(j, k)]
            faces = h[self.region] + h[self._shift(i)]
            self._e[:, i] += we * edges
            self._h[:, i] += wh * faces
        self.count += 1

    def result(self):
        """Independent NumPy E,H integrals (nf,3,nx,ny,nz) in V s/m and A s/m."""
        if not self.count:
            raise ValueError("no samples")
        xp = self._solver.xp
        host = np.copy if xp is np else xp.asnumpy
        e, h = host(self._e), host(self._h)
        if not np.isfinite(e).all() or not np.isfinite(h).all():
            raise FloatingPointError("non-finite field spectrum")
        return e, h

    def _area(self, axis, closed=False):
        axis = _integer(axis)
        if axis not in range(3) or self.shape[axis] != 1 or any(s.step != 1 for s in self.region):
            raise ValueError("require a unit-stride plane normal to the specified axis")
        area = 1.
        for i, (w, s) in enumerate(zip(self.grid.widths, self.region)):
            if i == axis:
                continue
            d = w[s]
            if closed:
                # Trapezoids end at the centers of cells on the adjacent faces.
                half = (d[1:] + d[:-1]) * 0.25
                d = np.r_[half, 0.] + np.r_[0., half]
            area = area * d.reshape(tuple(-1 if i == j else 1 for j in range(3)))
        return area

    def flux(self, axis, *, closed=False):
        """Signed +axis power spectrum (W s²), full cell widths for free planes."""
        area = self._area(axis, closed)
        e, h = self.result()
        return _power(axis, area, e, h.conj()).real

    def modes(self, axis, e_mode, h_mode):
        """Project onto the positive and negative waves of a lossless port.

        Supply NumPy mode profiles in SI, broadcastable to the result arrays.
        The reverse basis keeps transverse E and negates transverse H. Both
        directions share the supplied phase at the plane's cell center. The
        returned amplitudes are in sqrt(W) s, independent of mode power scale.
        """
        area = self._area(axis)
        e, h = self.result()
        for field in (e_mode, h_mode):
            shape = np.shape(field)
            if len(shape) not in (4, 5) or shape[-4] != 3 or not np.isfinite(field).all():
                raise ValueError("expected finite mode fields (3,nx,ny,nz), optionally per frequency")
        em = np.broadcast_to(e_mode, e.shape)
        hm = np.broadcast_to(h_mode, h.shape)
        p = _power(axis, area, em, hm.conj())
        norm = np.sqrt(_denominator(p.real, positive=True))
        if np.any(abs(p.imag) > 1e-6 * p.real):
            raise ValueError("expected a propagating mode with real power")
        electric = _power(axis, area, e, hm.conj()) / (2 * norm)
        magnetic = _power(axis, area, em.conj(), h) / (2 * norm)
        return electric + magnetic, electric - magnetic


def _power(axis, area, e, h):
    j, k = (axis + 1) % 3, (axis + 2) % 3
    density = e[:, j] * h[:, k] - e[:, k] * h[:, j]
    return 0.5 * np.sum(density * area, axis=(1, 2, 3))


class FluxBox:
    """Six planes bounding a source-free region at first/last cell centers."""

    def __init__(self, grid, region, frequencies_hz):
        region = _region(grid, region)
        self.faces = []
        for i, s in enumerate(region):
            if s.stop - s.start < 2 or s.step != 1:
                raise ValueError("box needs two or more adjacent cells along each axis")
            for j in (s.start, s.stop - 1):
                plane = list(region)
                plane[i] = slice(j, j+1)
                self.faces.append(Spectrum(grid, plane, frequencies_hz))

    def sample(self, solver):
        for face in self.faces:
            face.sample(solver)

    def result(self, source_power):
        """Outward normalized fluxes (x-,x+,y-,y+,z-,z+) and their signed sum.

        source_power is a positive vector in W s² from the same dt integral.
        A port on the box must not be counted again.
        """
        ref = _denominator(source_power, self.faces[0].frequencies_hz.shape, positive=True)
        values = np.stack([(1 if i % 2 else -1) * m.flux(i // 2, closed=True)
                           for i, m in enumerate(self.faces)]) / ref
        return values, values.sum(axis=0)
