"""A prescribed, finite 1 W incident wave on a physical plane.

This is an external field, not a replacement eigenmode of the receiving
mesh. Keep the receiver's port eigenvectors and dispersive sheet phases.
"""
from dataclasses import dataclass, replace
import numpy as np
from .core import C0
from .monitors import Z0
from .modes import _mean_next


def area_weights(x):
    x = np.asarray(x, float)
    d = np.diff(x)
    if x.ndim != 1 or not len(d) or not np.isfinite(d).all() or min(d) <= 0:
        raise ValueError("strict physical coordinates required")
    return (np.r_[0., d] + np.r_[d, 0.]) / 2


def interp_matrix(x, y):
    """Linear cardinal weights inside the full aperture, zero outside."""
    area_weights(x)
    y = np.asarray(y, float)
    if y.ndim != 1 or not np.isfinite(y).all():
        raise ValueError("invalid evaluation coordinates")
    j = np.searchsorted(x, y).clip(1, len(x) - 1)
    a = (y - x[j-1]) / (x[j] - x[j-1])
    mat = np.zeros((len(y), len(x)))
    row = np.arange(len(y))
    mat[row, j-1] = 1-a
    mat[row, j] = a
    mat[(y < x[0]) | (y > x[-1])] = 0.
    return mat


def interpolate(field, axes, points):
    left, right = [interp_matrix(x, y) for x, y in zip(axes, points)]
    return (left @ field) @ right.T


def _normalise(e, h, y, z):
    area = area_weights(y)[:, None]*area_weights(z)
    power = .5*((e[:,1]*h[:,2].conj()-e[:,2]*h[:,1].conj())*area).sum((1,2))
    if not (np.isfinite(power).all() and (power.real > 0).all()
            and np.all(abs(power.imag) < 1.e-11*power.real)):
        raise ValueError("not a forward lossless mode")
    scale = 1/np.sqrt(power.real[:,None,None,None])
    return e*scale, h*scale


@dataclass(frozen=True)
class Surface:
    """Columns in SI units; three templates at fc and fc +/- spacing."""
    y: np.ndarray
    z: np.ndarray
    f: np.ndarray
    e: np.ndarray
    h: np.ndarray
    lag: float

    @classmethod
    def from_modes(cls, modes, eps_x, centers, bounds, lag):
        """Reconstruct Ex,Hx by curl. Interpolate to physical cell centers."""
        if len(modes) != 3 or not np.isfinite(lag) or lag <= 0:
            raise ValueError("three templates and a positive delay required")
        f = np.array([m.frequency_hz for m in modes])
        if not (0 < f[0] < f[1] < f[2] < .5/lag):
            raise ValueError("aliased or unordered frequency nodes")
        axes = [np.r_[bound[0], c, bound[1]] for c,bound in zip(centers, bounds)]
        area_weights(axes[0])
        area_weights(axes[1])
        ee, hh = [], []
        for m in modes:
            if not all(np.array_equal(v,w) for v,w in zip((m.dy,m.dz),(modes[1].dy,modes[1].dz))):
                raise ValueError("reference grids differ")
            if np.vdot(m.e, modes[1].e) <= 0 or np.vdot(m.g, modes[1].g) <= 0:
                raise ValueError("inconsistent mode gauge")
            k = 2*np.sin(np.pi*m.frequency_hz*m.dt)/(C0*m.dt)
            def diff(u,j,plus):
                w = (m.dy,m.dz)[j]
                v = np.moveaxis(u,j,0)
                if plus:
                    d = (np.concatenate((v[1:],np.zeros_like(v[:1])))-v)/w[:,None]
                else:
                    dual = (w+np.r_[w[0],w[:-1]])*.5
                    d = (v-np.concatenate((np.zeros_like(v[:1]),v[:-1])))/dual[:,None]
                return np.moveaxis(d/k,0,j)
            ey, ez = m.e
            hz, nhy = m.g
            ex = 1j*(diff(hz,0,False)+diff(nhy,1,False))/eps_x
            hx = -1j*(diff(ez,0,True)-diff(ey,1,True))
            E = np.stack((_mean_next(_mean_next(ex,0),1),_mean_next(ey,1),_mean_next(ez,0)))
            H = np.stack((hx,-_mean_next(nhy,0),_mean_next(hz,1)))/Z0
            ee.append(np.pad(E,((0,0),(1,1),(1,1))))
            hh.append(np.pad(H,((0,0),(1,1),(1,1))))
        E,H = _normalise(np.stack(ee),np.stack(hh),*axes)
        if not (np.isfinite(E).all() and np.isfinite(H).all()):
            raise ValueError("nonfinite reference")
        return cls(*axes,f,E,H,lag)

    def coefficients(self, f):
        f = np.atleast_1d(np.asarray(f,float))
        if not np.all((f >= self.f[0]) & (f <= self.f[-1])):
            raise ValueError("outside the template band")
        x = np.cos(2*np.pi*self.lag*self.f)
        t = np.cos(2*np.pi*self.lag*f)
        return np.array([np.prod([(t-x[j])/(x[i]-x[j]) for j in range(3) if i!=j],
                                 axis=0) for i in range(3)]).T

    def fields(self, f):
        """Normalize the interpolated target. The FIR itself remains linear."""
        a = self.coefficients(f)
        def combine(q):
            return (a @ q.reshape(3,-1)).reshape(len(a),*q.shape[1:])
        return _normalise(combine(self.e),combine(self.h),self.y,self.z)

    def stagger(self, grid_modes, centers):
        """Apply the same prescribed tangential data to the two Yee lattices."""
        if len(grid_modes)!=3 or not np.array_equal([m.frequency_hz for m in grid_modes],self.f):
            raise ValueError("template frequencies differ")
        y,z = centers
        m = grid_modes[1]
        if len(y)!=len(m.dy) or len(z)!=len(m.dz):
            raise ValueError("wrong aperture")
        p = (y,z-m.dz/2)
        q = (y-m.dy/2,z)
        def at(v,pos):
            if np.any(v.imag):
                raise ValueError("complex transverse profile requires complex currents")
            return interpolate(v.real,(self.y,self.z),pos)
        e = np.stack((at(self.e[:,1],p),at(self.e[:,2],q)),axis=1)
        g = Z0*np.stack((at(self.h[:,2],p),-at(self.h[:,1],q)),axis=1)
        result = []
        for m,u,v in zip(grid_modes,e,g):
            incident = replace(m,e=u,g=v)
            E,H = incident.profiles()
            w = m.dy[:,None]*m.dz
            power = .5*np.sum(w*(E[1]*H[2]-E[2]*H[1]))
            if not np.isfinite(power) or power<=0:
                raise ValueError("non-forward mapped mode")
            result.append(replace(m,e=u/np.sqrt(power),g=v/np.sqrt(power)))
        return result
