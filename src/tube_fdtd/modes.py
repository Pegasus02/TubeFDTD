"""Full-vector x-directed Yee port modes and equivalent-current excitation.

Fits one nondispersive, real cross section. The transverse truncation is
zero extension (a one-cell dimension is invariant). Move the truncation
outward and check the aperture before using a mode as a physical reference.
Small sections use NumPy. More than 512 transverse sites require SciPy
for the sparse eigensolve on the host, for either time-stepping backend.
"""
from dataclasses import dataclass
from math import cos, exp, pi
from operator import index

import numpy as np

from .core import C0
from .monitors import Z0


def _mean_next(a, axis):
    if a.shape[axis] == 1:
        return a
    b = np.roll(a, -1, axis=axis)
    b[(slice(None),)*axis + (-1,)] = 0
    return (a + b) / 2


@dataclass(frozen=True)
class Mode:
    """Positive-x, real transverse fields on their respective Yee sites.

    e=(Ey,Ez), g=Z0*(Hz,-Hy). The phase origin is common to e and g.
    Normalize to 1 W by the same cell-center quadrature as Spectrum.
    """
    frequency_hz: float
    neff: float
    ez_fraction: float
    parity: float
    e: np.ndarray
    g: np.ndarray
    dx: float
    dy: np.ndarray
    dz: np.ndarray
    dt: float
    x_order: int = 2
    x_strength: float = 1.

    def shifts(self):
        """Derivative stencil on the matched, locally uniform x plateau."""
        if self.x_order == 2:
            return ((-.5, -1.), (.5, 1.))
        b = self.x_strength/24
        return ((-1.5, b), (-.5, -1-3*b), (.5, 1+3*b), (1.5, -b))

    @property
    def beta(self):
        return 2*pi*self.frequency_hz*self.neff/C0

    @property
    def modified_index(self):
        """Ratio of discrete difference symbols, not the propagation index."""
        s = np.sin(self.beta*self.dx/2)
        return (s*(1 + (self.x_order == 4)*self.x_strength*s*s/6)*C0*self.dt /
                (self.dx*np.sin(pi*self.frequency_hz*self.dt)))

    def profiles(self):
        """Transverse SI profiles (3,1,ny,nz) for Spectrum.modes on +x.

        Ex and Hx are not in the overlap and their placeholders are zero.
        """
        ey, ez = self.e
        hz, minus_hy = self.g
        zero = np.zeros_like(ey)
        e = np.stack([zero, _mean_next(ey, 1), _mean_next(ez, 0)])
        h = np.stack([zero, -_mean_next(minus_hy, 0), _mean_next(hz, 1)])
        return (e*cos(self.beta*self.dx/2))[:, None], (h/Z0)[:, None]


def _derivatives(w, k):
    """Forward primal and backward dual derivatives divided by modified k0."""
    n = w.size
    if n == 1:
        return np.zeros((1, 1)), np.zeros((1, 1))
    forward = np.eye(n, k=1) - np.eye(n)
    dual = (w + np.r_[w[0], w[:-1]])/2
    return forward/(w[:, None]*k), -forward.T/(dual[:, None]*k)


def _eigenpairs(dy, dz, eps, k):
    # Eliminate both longitudinal fields from the first-order curl pair.
    # q E = A G, q G = B E, q = modified beta / modified k0.
    n = dy.size*dz.size
    sparse = n > 512  # allow compact guide regressions with NumPy alone
    if sparse:
        try:
            from scipy.sparse import diags, eye, hstack, kron, vstack
            from scipy.sparse.linalg import eigs
        except ImportError as exc:
            raise RuntimeError("large port modes require SciPy (sparse eigensolver)") from exc
    else:
        diags, eye, hstack, kron, vstack = np.diag, np.eye, np.hstack, np.kron, np.vstack
    fy, by = (kron(d, eye(dz.size)) for d in _derivatives(dy, k))
    fz, bz = (kron(eye(dy.size), d) for d in _derivatives(dz, k))
    div = diags(1/eps[0].ravel()) @ hstack([by, bz])
    a = eye(2*n) + vstack([fy, fz]) @ div
    b = diags(eps[1:].ravel()) + vstack([-bz, by]) @ hstack([-fz, fy])
    op = a @ b
    if sparse:
        vals, vecs = eigs(op.tocsc(), k=6, sigma=eps.max()*1.01,
                          v0=np.random.default_rng(971).normal(size=2*n), tol=1e-10)
    else:
        vals, vecs = np.linalg.eig(op)
    for i in np.argsort(-vals.real):
        if vals[i].real <= 0 or abs(vals[i].imag) > 1e-8:
            continue
        e = vecs[:, i].real
        if np.linalg.norm(op @ e - vals[i]*e) > 1e-7 or np.linalg.norm(e) < .99:
            continue
        q = np.sqrt(vals[i].real)
        g = (b @ e) / q
        yield q, e.reshape(2, *eps.shape[1:]), g.reshape(2, *eps.shape[1:]), div @ g


def inverse_symbol(value, order, strength=1.):
    """Invert s + strength*s^3/6 for s=sin(beta*dx/2) on the local branch."""
    if (order not in (2, 4) or not 0 <= strength <= 1 or
            not 0 <= value < (1+strength/6 if order == 4 else 1)):
        raise ValueError("no resolved propagating branch")
    s = value
    if order == 4:
        for _ in range(6):
            s -= (s + strength*s**3/6 - value)/(1 + .5*strength*s*s)
    return 2*np.arcsin(s)


def fundamental_te(grid, eps_section, frequency_hz, *, ix, aperture=(slice(None), slice(None)),
                   cladding=1.444):
    """Find the highest-index guided, symmetric, nodeless Ez-dominant mode.

    eps_section is the full bare (3,ny,nz) section. Use the same transverse
    slices for source and ports. A symmetric z aperture and a single core
    centered in z are assumed. The returned index includes x and t dispersion.
    """
    y, z = aperture
    dy, dz = grid.dy[y], grid.dz[z]
    dx = grid.dx[index(ix)]
    eps = np.asarray(eps_section)
    if (eps.shape != (3, *grid.shape[1:]) or eps.dtype.kind not in "iuf"
            or not np.isfinite(eps).all() or eps.min() < 1):
        raise ValueError("expected finite diagonal relative permittivities >= 1")
    if (not 0 < frequency_hz < .5/grid.dt or not dy.size or not dz.size
            or any(s.step not in (None, 1) for s in aperture)
            or not np.allclose(dz, dz[::-1], rtol=1e-8, atol=0)):
        raise ValueError("invalid frequency or asymmetric port aperture")
    k0 = 2*pi*frequency_hz/C0
    k = 2*np.sin(pi*frequency_hz*grid.dt)/(grid.dt*C0)
    eps = eps[:, y, z].astype(float)
    area = dy[:, None]*dz
    strength = grid.x_strength(ix)
    for q, e, g, ex_imag in _eigenpairs(dy, dz, eps, k):
        if q*k*dx/2 >= 1+strength/6:
            continue
        neff = inverse_symbol(q*k*dx/2, grid.x_order, strength)/(dx*k0)
        if not cladding < neff < np.sqrt(eps.max()):
            continue
        ez = e[1]
        norm = np.sum(area*ez**2)
        fraction = norm/np.sum(area*(np.sum(e**2, axis=0) + ex_imag.reshape(area.shape)**2))
        if fraction < .55:
            continue
        parity = np.sum(area*ez*ez[:, ::-1])/norm
        # Use the center line through the high-index core.
        central = eps[2, :, dz.size//2]
        peak = np.flatnonzero(np.isclose(central, central.max()))
        row = peak[len(peak)//2]
        core = eps[2, row] > cladding**2 + 1e-8
        if not core.any() or parity <= .90 or np.any(ez[row, core]*ez[row, dz.size//2] <= 0):
            continue
        mode = Mode(frequency_hz, neff, fraction, parity, e, g, dx, dy, dz, grid.dt, grid.x_order, strength)
        em, hm = mode.profiles()
        power = .5*np.sum(area*(em[1, 0]*hm[2, 0] - em[2, 0]*hm[1, 0]))
        if power > 0:
            scale = np.sign(ez[row, dz.size//2])/np.sqrt(power)
            return Mode(frequency_hz, neff, fraction, parity, e*scale, g*scale,
                        dx, dy, dz, grid.dt, grid.x_order, strength)
    raise ValueError("no resolved forward fundamental TE mode in the search space")


class ModePulse:
    """One-sided x sheet with a Gaussian envelope, using a fixed carrier mode.

    At E node ix the total field starts. The adjacent exterior H face is
    corrected first. Both sheets are outside any source-free flux box.
    The carrier phase delay uses the discrete propagation constant. Finite
    bandwidth and finite transverse aperture leave injection errors to test.
    """

    def __init__(self, mode, ix, sigma_s, *, direction=1, center_s=None,
                 aperture=(slice(None), slice(None))):
        self.mode = mode
        self.ix = index(ix)
        self.aperture = tuple(aperture)
        if len(self.aperture) != 2 or not all(isinstance(s, slice) for s in self.aperture):
            raise ValueError("the source aperture needs two slices")
        self.sigma = sigma_s
        self.center = 6*sigma_s if center_s is None else center_s
        self.direction = direction
        self._bound = None
        if (direction not in (-1, 1) or not np.isfinite([self.sigma, self.center]).all()
                or sigma_s <= 0 or self.center < 0):
            raise ValueError("invalid pulse timing or direction")

    def waveform(self, t):
        tau = t - self.center
        return exp(-.5*(tau/self.sigma)**2)*cos(2*pi*self.mode.frequency_hz*tau)

    def spectrum(self, frequencies_hz, steps):
        """Nominal 1 W source field integral in sqrt(W) s. Check actual a_in too."""
        t = np.arange(index(steps))*self.mode.dt
        wave = np.array([self.waveform(ti) for ti in t])
        phase = 2j*pi*np.outer(np.atleast_1d(frequencies_hz), t)
        return (np.exp(phase) @ wave)*self.mode.dt

    def _check_sheet_material(self, solver):
        """Electric jumps use diagonal inverse eps after the curl correction.

        Reject active off-diagonal edges in the entire transverse sheet,
        including all x rows cut by a wide stencil. This also applies to
        broadband subclasses, before their injection tables are built.
        """
        correction = getattr(solver, "_interface", None)
        if correction is None:
            return
        if not hasattr(correction, "ids"):
            raise ValueError("cannot verify modal source against unknown interface")
        nx, ny, nz = solver.grid.shape
        y, z = self.aperture
        yl, yh, _ = y.indices(ny)
        zl, zh, _ = z.indices(nz)
        ids = correction.ids  # C-order flattened (component,x,y,z) edge indices
        plane = ids // (ny*nz)
        rows = (0,) if self.mode.x_order == 2 else tuple(
            j for j in range(-2, 3) if any(
                weight and ((self.direction*j >= 0) != (self.direction*(j+shift) >= 0))
                for shift, weight in self.mode.shifts()))
        hits = plane % nx == self.ix + rows[0]
        for j in rows[1:]:
            hits |= plane % nx == self.ix + j
        # No Ex current. Keep both Ey and Ez even at a zero of one profile.
        iy, iz = ids // nz % ny, ids % nz
        hits &= (plane >= nx) & (iy >= yl) & (iy < yh) & (iz >= zl) & (iz < zh)
        if bool(hits.any()):
            raise ValueError("electric modal sheet overlaps off-diagonal interface")

    def bind(self, solver):
        if self._bound is solver:
            return
        i, m, grid = self.ix, self.mode, solver.grid
        if m.x_order != grid.x_order:
            raise ValueError("source and solver must share the x derivative")
        layers = solver.pml.cells if solver.pml else (0, 0, 0)
        if not layers[0] < i < grid.dx.size-layers[0]-1 or grid.dt != m.dt:
            raise ValueError("source must be interior and match the modal time step")
        if not np.allclose(grid.dx[i-1:i+1], m.dx, rtol=1e-9, atol=0):
            raise ValueError("source needs matched x spacing on both sides")
        for w, mw, s, pad in zip(grid.widths[1:], (m.dy, m.dz), self.aperture, layers[1:]):
            lo, hi, stride = s.indices(len(w))
            if lo < pad or hi > len(w)-pad or stride != 1 or not np.array_equal(w[s], mw):
                raise ValueError("mode and source aperture must agree outside PML")
        self._check_sheet_material(solver)
        ih = i-1 if self.direction == 1 else i
        self._h_site = (slice(1, 3), ih, *self.aperture)
        self._e_site = (slice(1, 3), i, *self.aperture)
        scale = C0*grid.dt/m.dx
        xp = solver.xp
        # Magnetic jump is direction * (−Ez,Ey). Reversing propagation
        # flips both the magnetic profile and sheet normal in the E jump.
        self._dh = xp.asarray(np.stack([-m.e[1], m.e[0]])*self.direction*scale,
                              dtype=solver.h.dtype)
        self._de = xp.asarray(m.g*scale, dtype=solver.e.dtype)*solver._inv_eps[self._e_site]
        self._delay = m.neff*m.dx/(2*C0)
        if m.x_order == 4:
            if m.x_strength != grid.x_strength(i):
                raise ValueError("source does not match the local x stencil strength")
            # i denotes an E node. Under x reflection node i maps to N-i
            # while a cell width at j maps to N-1-j. Check the same seven
            # widths and PML clearances in the direction of propagation.
            dx = grid.dx if self.direction == 1 else grid.dx[::-1]
            node = i if self.direction == 1 else dx.size-i
            if (node < layers[0]+4 or node+4 >= dx.size-layers[0]
                    or np.any(dx[node-3:node+4] != m.dx)):
                raise ValueError("fourth-order sheet needs a uniform interior stencil")
            self._wide_h, self._wide_e = self._jumps(solver, scale)
        self._bound = solver
        self.first_step = solver.steps
        self.count = 0

    def _jumps(self, solver, scale):
        """Apply [mask,D] to the incident mode on every cut stencil link.

        Integer positions denote E nodes, half integers H. Reverse the
        mask and magnetic polarization together for reverse incidence.
        """
        m, d = self.mode, self.direction
        result = []
        for magnetic in (True, False):
            rows = []
            offset = .5 if magnetic else 0.
            field = np.stack([m.e[1], -m.e[0]]) if magnetic else -d*m.g
            for row in range(-2, 3):
                pos = row + offset
                delays = []
                for shift, weight in m.shifts():
                    x = pos + shift
                    jump = int(d*pos >= 0) - int(d*x >= 0)
                    if jump:
                        delays.append((weight*jump, -2*d*x*self._delay))
                if delays:
                    site = (slice(1, 3), self.ix+row, *self.aperture)
                    a = solver.xp.asarray(field*scale, dtype=solver.e.dtype)
                    if not magnetic:
                        a *= solver._inv_eps[site]
                    rows.append((site, a, delays))
            result.append(rows)
        return result

    def _inject(self, field, rows, t):
        for site, amplitude, delays in rows:
            field[site] += amplitude*sum(w*self.waveform(t+lag) for w, lag in delays)

    def add_h(self, solver):
        if self.mode.x_order == 4:
            self._inject(solver.h, self._wide_h, solver.steps*self.mode.dt)
            return
        solver.h[self._h_site] += self._dh*self.waveform(solver.steps*self.mode.dt)

    def add_e(self, solver):
        t = (solver.steps+.5)*self.mode.dt
        if self.mode.x_order == 4:
            self._inject(solver.e, self._wide_e, t)
        else:
            solver.e[self._e_site] += self._de*self.waveform(t + self._delay)
        self.count += 1
