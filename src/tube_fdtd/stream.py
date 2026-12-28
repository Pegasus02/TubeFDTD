"""Single-device, time-blocked SI field integrals. One uniform sample per step."""
import math
import numpy as np

from .monitors import Spectrum, Z0

# FP64 even for the four-edge sum. Never store reduced precision history.
_SOURCE = r"""
extern "C" __global__ void single(
    const float *e, const float *h, double2 *E, double2 *H,
    const double2 *phase, int step,
    int nx, int ny, int nz, int i0, int j0, int k0, int di, int dj, int dk,
    int ax, int ay, int az)
{
    int p = blockIdx.x*blockDim.x + threadIdx.x, n=ax*ay*az;
    if (p >= n) return;
    int q = ((i0+di*(p/(ay*az)))*ny+j0+dj*((p/az)%ay))*nz+k0+dk*(p%az);
    int d[3] = {ny*nz,nz,1};
    const double2 pe=phase[2*step], ph=phase[2*step+1];
    #pragma unroll
    for (int a=0; a<3; ++a) {
        int i=q+a*nx*ny*nz, b=d[(a+1)%3], c=d[(a+2)%3], j=p+a*n;
        double u=double(e[i])+e[i+b]+e[i+c]+e[i+b+c];
        double v=double(h[i])+h[i+d[a]];
        double2 r=E[j], s=H[j];
        r.x+=u*pe.x; r.y+=u*pe.y;
        s.x+=v*ph.x; s.y+=v*ph.y;
        E[j]=r; H[j]=s;
    }
}
extern "C" __global__ void gather(
    const float *e, const float *h, double *scratch, int slot,
    int nx, int ny, int nz, int i0, int j0, int k0, int di, int dj, int dk,
    int ax, int ay, int az)
{
    int p = blockIdx.x * blockDim.x + threadIdx.x;
    int n = ax*ay*az;
    if (p>=n) return;
    int q = ((i0+di*(p/(ay*az)))*ny+j0+dj*((p/az)%ay))*nz+k0+dk*(p%az);
    int d[3] = {ny*nz,nz,1};
    #pragma unroll
    for(int a=0;a<3;++a){
        int i=q+a*nx*ny*nz, b=d[(a+1)%3], c=d[(a+2)%3];
        scratch[(6*slot+a)*n+p] = double(e[i])+e[i+b]+e[i+c]+e[i+b+c];
        scratch[(6*slot+3+a)*n+p] = double(h[i])+h[i+d[a]];
    }
}
extern "C" __global__ void integrate(
    const double *scratch, const double *phase, double2 *e, double2 *h,
    int n, int nf, int start, int count)
{
    int i=blockIdx.x*blockDim.x+threadIdx.x;
    if (i>=6*n) return;
    bool magnetic=i>=3*n;
    double v[16];
    #pragma unroll
    for (int t=0;t<16;t++) v[t]= t<count ? scratch[t*6*n+i] : 0.;
    double2 *out=(magnetic?h:e)+(i%(3*n));
    for (int f=0;f<nf;f++){
        double2 z=out[3*n*f];
        const double *c=phase+4*(start*nf+f)+(magnetic?2:0);
        #pragma unroll
        for (int t=0;t<16;t++){
            if(t<count){
                z.x+=v[t]*c[4*nf*t];
                z.y+=v[t]*c[4*nf*t+1];
            }
        }
        out[3*n*f]=z;
    }
}
"""


class StreamSpectrum(Spectrum):
    """Preserve rectangular integration and positive DFT sign, including H lag.

    Use result() to flush a partial block. Spectra with one frequency use
    a single scratch frame. Restricted to genuine 3D FP32 CUDA fields.
    """
    def __init__(self, grid, region, frequencies_hz, steps, *, fused=False):
        super().__init__(grid, region, frequencies_hz)
        if min(grid.shape) < 2 or steps < 1 or int(steps) != steps:
            raise ValueError("need 3D data and a positive number of steps")
        self.steps = int(steps)
        self.block = 16 if len(self.frequencies_hz)>1 else 1
        self.fused = fused and self.block == 1
        self.n = math.prod(self.shape)
        if max(self.n*6*self.block, math.prod(grid.shape)*3,
               self.n*3*len(self.frequencies_hz), self.steps*4*len(self.frequencies_hz)) >= 2**31:
            raise ValueError("monitor exceeds kernel indexing range")
        self._pending = 0

    @property
    def device_bytes(self):
        return (self.n*6*8*(0 if self.fused else self.block)
                + len(self.frequencies_hz)*(96*self.n+32*self.steps))

    def _bind(self, solver):
        if solver.backend != 'cuda' or solver.e.dtype != np.float32:
            raise ValueError("requires CUDA FP32 stepping")
        cp = solver.xp
        module = cp.RawModule(code=_SOURCE, options=("--std=c++14",))
        self._gather = module.get_function("gather")
        self._integrate = module.get_function("integrate")
        self._single = module.get_function("single")
        nf = len(self.frequencies_hz)
        angle = 2j*np.pi*self.frequencies_hz*self.grid.dt
        p = np.exp(np.arange(1,self.steps+1)[:,None]*angle)*self.grid.dt
        phases = np.stack([p*.25, p*np.exp(-.5*angle)*(.5/Z0)], axis=2)
        self._phase = cp.asarray(np.ascontiguousarray(phases))
        self._e = cp.zeros((nf,3,*self.shape), cp.complex128)
        self._h = cp.zeros_like(self._e)
        if not self.fused:
            self._buf = cp.empty((self.block,6,self.n), cp.float64)
        self._args = tuple(np.int32(i) for i in (*self.grid.shape,
            *(s.start for s in self.region), *(s.step for s in self.region), *self.shape))
        self._solver = solver
        self.first_step = 1

    def sample(self, solver):
        if (solver.grid is not self.grid or solver.steps != self.count+1 or
                self.count >= self.steps or (self.count and solver is not self._solver)):
            raise ValueError("stream requires the same solver and consecutive steps from 1")
        if self.count == 0:
            self._bind(solver)
        if self.fused:
            self._single(((self.n+127)//128,), (128,),
                         (solver.e, solver.h, self._e, self._h, self._phase,
                          np.int32(self.count), *self._args))
            self.count += 1
            return
        self._gather(((self.n+127)//128,), (128,),
                     (solver.e, solver.h, self._buf, np.int32(self._pending), *self._args))
        self.count += 1
        self._pending += 1
        if self._pending == self.block or self.count == self.steps:
            self.flush()

    def flush(self):
        if self._pending:
            self._integrate(((6*self.n+127)//128,), (128,),
                            (self._buf, self._phase, self._e, self._h, np.int32(self.n),
                             np.int32(len(self.frequencies_hz)), np.int32(self.count-self._pending),
                             np.int32(self._pending)))
            self._pending = 0

    def result(self):
        self.flush()
        return super().result()
