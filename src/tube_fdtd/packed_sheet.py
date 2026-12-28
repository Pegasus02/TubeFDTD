"""Fuse prescribed three-template current rows. FP64 accumulation, FP32 write."""
import numpy as np

_CODE = r"""
extern "C" __global__ void sheet(float *dst, const double *fields, const double *coeff,
        int nstep, int nx, int ny, int nz, int x, int y, int z, int dy, int dz){
    int q = blockIdx.x*blockDim.x+threadIdx.x;
    int plane = 2*dy*dz;
    if(q>=3*plane) return;
    int r=q/plane, a=q%plane;
    const double *f=fields+(3*r)*plane+a;
    const double *w=coeff+9*nstep+3*r;
    double b=f[0]*w[0]+f[plane]*w[1]+f[2*plane]*w[2];
    int pos=(((1+a/(dy*dz))*nx+x+r)*ny+y+(a/dz)%dy)*nz+z+a%dz;
    dst[pos]=(float)((double)dst[pos]+b);
}
"""


class PackedSheet:
    """Mix in ahead of PlanePulse. Select packed=False to retain the reference."""
    packed = False

    def bind(self, solver):
        if self._bound is solver:
            return
        super().bind(solver)
        if not self.packed or solver.backend != "cuda":
            return
        xp = solver.xp
        def pack(rows):
            if len(rows)!=3 or len(self.modes)!=3 or not self.accurate:
                raise ValueError("requires three active fourth-order rows and FP64 coefficients")
            xs = [site[1] for site,_,_ in rows]
            if xs != list(range(xs[0],xs[0]+3)):
                raise ValueError("non-contiguous rows")
            y,z = self.aperture
            fields = xp.ascontiguousarray(xp.stack([v for _,v,_ in rows]))
            coeff = xp.ascontiguousarray(xp.stack([w for _,_,w in rows],axis=1))
            dims = solver.grid.shape
            dy,dz = len(self.mode.dy),len(self.mode.dz)
            if (fields.shape!=(3,3,2,dy,dz) or coeff.shape!=(self.steps,3,3)
                    or fields.dtype!=np.float64 or coeff.dtype!=np.float64
                    or 3*int(np.prod(dims)) >= 2**31
                    or not all(a.step in (None,1) and a.start is not None and a.start>=0
                               for a in (y,z))):
                raise ValueError("invalid packed layout")
            return ((6*dy*dz+127)//128, fields, coeff,
                    tuple(map(np.int32,(*dims,xs[0],y.start,z.start,dy,dz))))
        self._launch = xp.RawKernel(_CODE,"sheet",options=("--fmad=false",))
        self._packs = {id(rows):pack(rows) for rows in (self._magnetic,self._electric)}

    def _apply(self, solver, rows, dest):
        if self.packed and solver.backend=="cuda":
            if solver.steps>=self.steps:
                raise ValueError("source time exceeded")
            if solver.steps<self.stop:
                n,fields,coeff,dims = self._packs[id(rows)]
                if not dest.flags.c_contiguous or dest.dtype!=np.float32:
                    raise ValueError("invalid output state")
                self._launch((n,),(128,),(dest,fields,coeff,np.int32(solver.steps),*dims))
        else:
            super()._apply(solver, rows, dest)
