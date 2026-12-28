// Periodic or CPML Yee updates. Each CUDA thread owns one cell's three
// destination components. Components are contiguous (nx,ny,nz) arrays.
// H is stored as Z0*H, and each 1-D metric already includes c*dt.
#ifdef TUBE_PACKED
using Offset = unsigned;
#else
using Offset = unsigned long long;
#endif

#ifdef TUBE_X4
#define BOND_ARG , const float* bond
#define BOND_PASS , bond
#else
#define BOND_ARG
#define BOND_PASS
#endif

template<bool forward>
__device__ __forceinline__ Offset neighbor(
    Offset p, unsigned i, unsigned n, Offset stride)
{
    const Offset wrap = (n - 1) * stride;
    if (forward) return i + 1 == n ? p - wrap : p + stride;
    return i == 0 ? p + wrap : p - stride;
}

template<bool forward>
__device__ __forceinline__ float difference(float center, float adjacent)
{
    return forward ? adjacent - center : center - adjacent;
}

// Independent histories for each curl term; limbs are packed low then high.
// A tangential index enumerates the other two axes in row-major order.
struct Layer {
    float* psi;
    const float* coeff;
    unsigned m;
};

template<bool magnetic, bool contiguous = false>
__device__ __forceinline__ void stretch_pair(
    float& a, float& b, float u, float v, float metric, Layer l,
    unsigned i, unsigned n, Offset tangential, Offset area)
{
    if (i >= l.m && i < n - l.m) return;
    if (magnetic ? i + 1 == n : i == 0) {
        const float ghost = magnetic ? -metric : metric;
        a = ghost * u;
        b = ghost * v;
    }
    const unsigned row = i < l.m ? i : i - (n - 2*l.m);
    const Offset s = contiguous ? tangential*(2*l.m) + row : row*area + tangential;
    const Offset t = s + 2*l.m*area;
    const float decay = l.coeff[row], drive = l.coeff[2*l.m + row];
    const float pa = decay*l.psi[s] + drive*a;
    const float pb = decay*l.psi[t] + drive*b;
    l.psi[s] = pa;
    l.psi[t] = pb;
    a += pa;
    b += pb;
}

#ifdef TUBE_X4
// The backward curl filters H before differencing. The weighted stencil
// uses h_i L_i = h_{i-1} R_{i-1} to absorb the neighboring slope metrics.
template<bool magnetic>
__device__ __forceinline__ float wide_x(
    const float *u, Offset p, unsigned i, unsigned n, Offset plane,
    const float *b)
{
    const unsigned prev = i ? i-1 : n-1;
    const unsigned next = i+1 == n ? 0 : i+1;
    const Offset left = neighbor<false>(p, i, n, plane);
    const Offset right = neighbor<true>(p, i, n, plane);
    const float a = u[p] - u[left], c = u[right] - u[p];
#ifdef TUBE_WEIGHTED
    const float *l = b, *r = b+n;
    if (magnetic) {
        float d = u[neighbor<true>(right, next, n, plane)] - u[right];
        return c + ((l[i]+r[i])*c - (r[prev]*a + l[next]*d));
    }
    float d = u[left] - u[neighbor<false>(left, prev, n, plane)];
    return a + ((l[i]+r[prev])*a - (r[i]*c + l[prev]*d));
#else
    if (magnetic) {
        float d = u[neighbor<true>(right, next, n, plane)] - u[right];
        return c + (b[i]*(c-a) + b[next]*(c-d));
    }
    float d = u[left] - u[neighbor<false>(left, prev, n, plane)];
    return a + (2.f*b[i]*a - (b[next]*c + b[prev]*d));
#endif
}
#endif

template<bool magnetic, bool absorbing = false>
__device__ __forceinline__ void advance(
    float* __restrict__ dst, const float* src, const float* inv_eps,
    const float* sx, const float* sy, const float* sz,
    unsigned nx, unsigned ny, unsigned nz,
    Layer lx, Layer ly, Layer lz BOND_ARG)
{
    // A warp runs along z, the unit-stride axis of a C-order array.
    const unsigned z = blockIdx.x * blockDim.x + threadIdx.x;
    const unsigned y = blockIdx.y * blockDim.y + threadIdx.y;
    const unsigned x = blockIdx.z * blockDim.z + threadIdx.z;
    if (x >= nx || y >= ny || z >= nz) return;

    const Offset plane = Offset(ny) * nz;
    const Offset volume = Offset(nx) * plane;
    const Offset p = Offset(x) * plane + Offset(y) * nz + z;
    const Offset px = neighbor<magnetic>(p, x, nx, plane);
    const Offset py = neighbor<magnetic>(p, y, ny, nz);
    const Offset pz = neighbor<magnetic>(p, z, nz, 1);
    const float* ux = src;
    const float* uy = src + volume;
    const float* uz = src + 2 * volume;

#ifdef TUBE_X4
    float xy = sx[x] * wide_x<magnetic>(uy, p, x, nx, plane, bond);
    float xz = sx[x] * wide_x<magnetic>(uz, p, x, nx, plane, bond);
#else
    float xy = sx[x] * difference<magnetic>(uy[p], uy[px]);
    float xz = sx[x] * difference<magnetic>(uz[p], uz[px]);
#endif
    float yz = sy[y] * difference<magnetic>(uz[p], uz[py]);
    float yx = sy[y] * difference<magnetic>(ux[p], ux[py]);
    float zx = sz[z] * difference<magnetic>(ux[p], ux[pz]);
    float zy = sz[z] * difference<magnetic>(uy[p], uy[pz]);
    if (absorbing) {
        stretch_pair<magnetic>(xy, xz, uy[p], uz[p], sx[x], lx, x, nx,
                               Offset(y)*nz+z, plane);
        stretch_pair<magnetic>(yz, yx, uz[p], ux[p], sy[y], ly, y, ny,
                               Offset(x)*nz+z, Offset(nx)*nz);
        // A warp follows z. Pack the histories of the two z slabs
        // next to one another for each (x,y), avoiding plane strides.
#ifdef TUBE_PACKED
        stretch_pair<magnetic,true>(zx, zy, ux[p], uy[p], sz[z], lz, z, nz,
#else
        stretch_pair<magnetic>(zx, zy, ux[p], uy[p], sz[z], lz, z, nz,
#endif
                               Offset(x)*ny+y, Offset(nx)*ny);
    }
    const float cx = yz - zy, cy = zx - xz, cz = xy - yx;

    if (magnetic) {
        dst[p]              -= cx;
        dst[p + volume]     -= cy;
        dst[p + 2 * volume] -= cz;
    } else {
#ifdef TUBE_X_INVARIANT
        const Offset a = y*nz + z, stride = plane;
#else
        const Offset a = p, stride = volume;
#endif
        dst[p]              += inv_eps[a] * cx;
        dst[p + volume]     += inv_eps[a + stride] * cy;
        dst[p + 2 * volume] += inv_eps[a + 2 * stride] * cz;
    }
}

extern "C" __global__ void update_h(
    float* h, const float* e,
    const float* sx, const float* sy, const float* sz,
    unsigned nx, unsigned ny, unsigned nz BOND_ARG)
{
    advance<true>(h, e, nullptr, sx, sy, sz, nx, ny, nz, {}, {}, {} BOND_PASS);
}

extern "C" __global__ void update_e(
    float* e, const float* h, const float* inv_eps,
    const float* sx, const float* sy, const float* sz,
    unsigned nx, unsigned ny, unsigned nz BOND_ARG)
{
    advance<false>(e, h, inv_eps, sx, sy, sz, nx, ny, nz, {}, {}, {} BOND_PASS);
}

extern "C" __global__ void update_pml_h(
    float* h, const float* e,
    const float* sx, const float* sy, const float* sz,
    unsigned nx, unsigned ny, unsigned nz,
    float* px, const float* bx, unsigned mx,
    float* py, const float* by, unsigned my,
    float* pz, const float* bz, unsigned mz BOND_ARG)
{
    advance<true,true>(h, e, nullptr, sx, sy, sz, nx, ny, nz,
                       {px,bx,mx}, {py,by,my}, {pz,bz,mz} BOND_PASS);
}

extern "C" __global__ void update_pml_e(
    float* e, const float* h, const float* inv_eps,
    const float* sx, const float* sy, const float* sz,
    unsigned nx, unsigned ny, unsigned nz,
    float* px, const float* bx, unsigned mx,
    float* py, const float* by, unsigned my,
    float* pz, const float* bz, unsigned mz BOND_ARG)
{
    advance<false,true>(e, h, inv_eps, sx, sy, sz, nx, ny, nz,
                        {px,bx,mx}, {py,by,my}, {pz,bz,mz} BOND_PASS);
}
