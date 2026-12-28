"""Full time sampling, local complex moments, FP64 band reconstruction."""
import math
import numpy as np

from .monitors import Z0
from .stream import StreamSpectrum, _SOURCE

_PANEL = 256
_RANK = 9

_CUDA = r"""
extern "C" __global__ void moments(
    const double* buf, const double2* w, double2* scratch,
    int n, int start, int count, int reset)
{
    const int i = blockIdx.x*blockDim.x + threadIdx.x;
    if (i>=n) return;
    double v[16];
    #pragma unroll
    for (int t=0;t<16;t++)
        v[t]= t<count ? buf[n*t+i] : 0.;
    #pragma unroll 1
    for (int j=0;j<9;j++) {
        double2 a = reset ? make_double2(0.,0.) : scratch[n*j+i];
        #pragma unroll
        for (int t=0;t<16;t++) {
            if (t<count) {
                double2 u=w[(start+t)*9+j];
                a.x += v[t]*u.x;
                a.y += v[t]*u.y;
            }
        }
        scratch[n*j+i]=a;
    }
}
extern "C" __global__ void project(
    const double2 *scratch, const double *poly, const double2 *phase,
    double2 *e, double2 *h,int n,int nf,int panel)
{
    const int i=blockIdx.x*blockDim.x+threadIdx.x;
    if(i>=6*n) return;
    bool mag=i>=3*n;
    double2 m[9];
    #pragma unroll
    for(int j=0;j<9;j++) m[j]=scratch[6*n*j+i];
    double2 *out=(mag?h:e)+(i%(3*n));
    for(int f=0;f<nf;f++) {
        double a=0.,b=0.;
        #pragma unroll
        for(int j=0;j<9;j++){
            // powers of i, the real sign is in poly.
            double c=poly[9*f+j];
            a += c*((j%2)?-m[j].y:m[j].x);
            b += c*((j%2)? m[j].x:m[j].y);
        }
        double2 rot=phase[2*(panel*nf+f)+int(mag)];
        double2 z=out[3*n*f];
        z.x += a*rot.x-b*rot.y;
        z.y += b*rot.x+a*rot.y;
        out[3*n*f]=z;
    }
}
"""


def panel_weights(frequency_hz, dt, steps):
    """Factor the two positive-sign rectangular DFT matrices.

    k = step-1. tau is +/-127.5 time steps about the panel midpoint.
    Separate the carrier exp(i*w0*k*dt) and expand only exp(i*dw*tau).
    The absolute remainder bound here excludes FP rounding.
    """
    f = np.asarray(frequency_hz, float)
    if (f.ndim != 1 or not len(f) or not np.all(np.isfinite(f)) or
            f.min() <= 0 or not 0 < dt < .5/f.max() or steps <= 0):
        raise ValueError("invalid DFT band or duration")
    omega = 2*np.pi*f*dt
    center = .5*(omega.min()+omega.max())
    diff = omega-center
    scale = (_PANEL-1)*.5
    radius = np.max(abs(diff))*scale
    bound = radius**_RANK/math.factorial(_RANK)
    if bound > 1e-16:
        raise ValueError("band too wide for degree eight; use direct integration")
    k = np.arange(steps)
    x = (k % _PANEL)/scale-1.
    carrier = np.exp(1j*center*k)
    moments = carrier[:, None]*x[:, None]**np.arange(_RANK)
    poly = np.array([(diff*scale)**j*((-1)**(j//2))/math.factorial(j)
                     for j in range(_RANK)]).T.copy()
    origin = (np.arange(0, steps, _PANEL)+scale)[:, None]
    rotate = np.exp(1j*origin*diff)*dt
    phase = np.stack([rotate*np.exp(1j*omega)*.25,
                      rotate*np.exp(.5j*omega)*(.5/Z0)], axis=2)
    return moments, poly, phase, float(bound)


def share_panel_weights(solver, panels):
    """Opt in before frame one on one CUDA solver's current device.

    Share only read-only DFT coefficients. Keep per-panel sample buffers,
    scratch, output, counters and partial flushes independent. device_bytes
    remains a conservative per-panel estimate including all coefficients.
    """
    panels = tuple(panels)
    if (solver.backend != "cuda" or solver.e.dtype != np.float32
            or solver.e.device.id != solver.xp.cuda.Device().id or solver.steps
            or not panels or len(set(map(id, panels))) != len(panels)
            or any(type(m) is not PanelSpectrum or m.grid is not solver.grid
                   or m.count or hasattr(m, "_shared_solver") for m in panels)):
        raise ValueError("expected fresh panels on one fresh CUDA solver")
    tables = {}
    groups = []
    for m in panels:
        key = m.steps, tuple(m.frequencies_hz)
        if key not in tables:
            tables[key] = m._weights, tuple(map(solver.xp.asarray, m._weights[:-1]))
        host, device = tables[key]
        if not all(np.array_equal(x, y) for x, y in zip(host, m._weights)):
            raise ValueError("inconsistent coefficients for a shared DFT band")
        groups.append((host, device))
    solver.synchronize()
    for m, (host, device) in zip(panels, groups):
        m._weights = host
        m._shared_solver = solver
        m._w, m._poly, m._phase = device
    return len(tables)


class PanelSpectrum(StreamSpectrum):
    """CUDA integral with 16-frame gather, 256-time-step local expansion.

    result() may flush partial panels, including several times. This
    changes addition order, never the time origin or the next sample.
    """
    def __init__(self, grid, region, frequencies_hz, steps):
        super().__init__(grid, region, frequencies_hz, steps)
        if (self.block != 16 or self.steps*_RANK >= 2**31
                or self.n*6*_RANK >= 2**31):
            raise ValueError("need multi-bin data and signed 32-bit indexing")
        self._points = 0
        self._weights = panel_weights(self.frequencies_hz, grid.dt, self.steps)
        self.remainder_bound = self._weights[-1]

    @property
    def device_bytes(self):
        return (self.n*6*(8*self.block+16*_RANK)
                +96*self.n*len(self.frequencies_hz)
                +sum(v.nbytes for v in self._weights[:-1]))

    def _bind(self, solver):
        if solver.backend != "cuda" or solver.e.dtype != np.float32:
            raise ValueError("requires CUDA FP32 stepping")
        cp = solver.xp
        module = cp.RawModule(code=_SOURCE+_CUDA, options=("--std=c++14",))
        self._gather = module.get_function("gather")
        self._moment = module.get_function("moments")
        self._project = module.get_function("project")
        if not hasattr(self, "_shared_solver"):
            self._w, self._poly, self._phase = map(cp.asarray, self._weights[:-1])
        elif solver is not self._shared_solver:
            raise ValueError("shared panel tables belong to another solver")
        self._e = cp.zeros((len(self.frequencies_hz),3,*self.shape), cp.complex128)
        self._h = cp.zeros_like(self._e)
        self._buf = cp.empty((16,6,self.n), cp.float64)
        self._scratch = cp.empty((_RANK,6,self.n), cp.complex128)
        self._args = tuple(np.int32(i) for i in (*self.grid.shape,
            *(s.start for s in self.region), *(s.step for s in self.region), *self.shape))
        self._solver = solver
        self.first_step = 1

    def sample(self, solver):
        if (solver.grid is not self.grid or solver.steps != self.count+1
                or self.count >= self.steps or (self.count and solver is not self._solver)):
            raise ValueError("requires consecutive frames from one solver")
        if not self.count:
            self._bind(solver)
        self._gather(((self.n+127)//128,), (128,),
                     (solver.e, solver.h, self._buf, np.int32(self._pending), *self._args))
        self.count += 1
        self._pending += 1
        if self.count == self.steps or self.count % _PANEL == 0:
            self.flush()
        elif self._pending == self.block:
            self._reduce()

    def _reduce(self):
        if self._pending:
            self._moment(((6*self.n+127)//128,), (128,),
                         (self._buf, self._w, self._scratch, np.int32(6*self.n),
                          np.int32(self.count-self._pending), np.int32(self._pending),
                          np.int32(self._points == 0)))
            self._points += self._pending
            self._pending = 0

    def flush(self):
        self._reduce()
        if self._points:
            self._project(((6*self.n+127)//128,), (128,),
                          (self._scratch, self._poly, self._phase, self._e, self._h,
                           np.int32(self.n), np.int32(len(self.frequencies_hz)),
                           np.int32((self.count-1)//_PANEL)))
            self._points = 0
