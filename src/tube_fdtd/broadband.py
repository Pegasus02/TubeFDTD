"""Frequency-dependent equivalent currents for the real 1 W +x/-x mode family.

Interpolate each stencil crossing (including its propagation phase) in
angular frequency. Apply that polynomial analytically to a Gaussian pulse.
This avoids periodic time wrap and requires no spectral decimation.
"""
from math import pi
from operator import index

import numpy as np

from .core import C0
from .modes import ModePulse


class BroadbandPulse(ModePulse):
    """Odd, centered interpolation rule on a uniform x source neighborhood.

    Modes share a continuous, real transverse gauge. Finite-aperture error
    and polynomial truncation are independent of the time integration.
    """

    def __init__(self, modes, ix, sigma_s, steps, **kwargs):
        self.modes = tuple(modes)
        size = len(self.modes)
        if size not in (3, 5, 7):
            raise ValueError("need three, five or seven mode samples")
        self.steps = index(steps)
        if self.steps <= 0:
            raise ValueError("empty time window")
        super().__init__(self.modes[size//2], ix, sigma_s, **kwargs)
        m = self.mode
        f = np.array([v.frequency_hz for v in self.modes])
        if not (np.all(np.isfinite(f)) and np.all(np.diff(f)>0)
                and f[0]>0 and f[-1]<.5/m.dt):
            raise ValueError("modes must be in ascending frequency order below Nyquist")
        for v in self.modes:
            if (v.x_order != m.x_order or v.x_strength != m.x_strength or
                    v.dt != m.dt or v.dx != m.dx or
                    not np.array_equal(v.dy,m.dy) or not np.array_equal(v.dz,m.dz)
                    or np.vdot(v.e, m.e) <= 0 or np.vdot(v.g, m.g) <= 0):
                raise ValueError("inconsistent mode family or gauge")
        x = (f-m.frequency_hz)*(2*pi*self.sigma)
        matrix = np.vander(x, increasing=True)
        if np.linalg.cond(matrix)>1e7:
            raise ValueError("ill-conditioned frequency samples")
        self._inverse = np.linalg.inv(matrix)
        self._beta = np.array([v.beta for v in self.modes])

    def weights(self, offset, half_time):
        """Real node weights at t=(n+half_time)dt for field at x=offset*dx."""
        m = self.mode
        tau = (np.arange(self.steps)+half_time)*m.dt-self.center
        x = tau/self.sigma
        gaussian = np.exp(-.5*x*x-2j*pi*m.frequency_hz*tau)
        # i d/dt on exp(-i omega t) multiplies by omega. Differentiate
        # the envelope only for detuning measured from the carrier.
        hermite = np.polynomial.hermite_e.hermevander(x,len(self.modes)-1)
        basis = hermite*((-1j)**np.arange(len(self.modes)))
        phase = np.exp(1j*self.direction*offset*m.dx*self._beta)
        return ((gaussian[:,None]*basis @ self._inverse)*phase).real

    def _rows(self, solver, magnetic):
        m, d, xp = self.mode, self.direction, solver.xp
        scale = C0*m.dt/m.dx
        field = np.stack([np.stack([v.e[1],-v.e[0]]) if magnetic
                          else -d*v.g for v in self.modes])*scale
        shifts = m.shifts()
        for row in range(-2,3):
            pos = row + (.5 if magnetic else 0.)
            coeff = np.zeros((self.steps,len(self.modes)))
            for delta,weight in shifts:
                x = pos+delta
                jump = int(d*pos>=0)-int(d*x>=0)
                if jump:
                    coeff += weight*jump*self.weights(x,0. if magnetic else .5)
            if np.any(coeff):
                site = (slice(1,3),self.ix+row,*self.aperture)
                data = xp.asarray(field,dtype=solver.e.dtype)
                if not magnetic:
                    data = data*solver._inv_eps[site]
                yield site, data, xp.asarray(coeff,dtype=solver.e.dtype)

    def bind(self, solver):
        if self._bound is solver:
            return
        if solver.steps:
            raise ValueError("bind pulse before stepping")
        super().bind(solver)
        self._magnetic = tuple(self._rows(solver,True))
        self._electric = tuple(self._rows(solver,False))

    def _apply(self, solver, rows, dest):
        n = solver.steps
        if n >= self.steps:
            raise ValueError("excitation window exhausted")
        for site, fields, weights in rows:
            # Explicit scalar products, no TF32 GEMM or reduced-precision modes.
            dest[site] += solver.xp.sum(fields*weights[n,:,None,None,None],axis=0)

    def add_h(self, solver):
        self._apply(solver,self._magnetic,solver.h)

    def add_e(self, solver):
        self._apply(solver,self._electric,solver.e)
        self.count += 1
