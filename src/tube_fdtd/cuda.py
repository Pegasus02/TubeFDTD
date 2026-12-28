"""Single-GPU periodic or CPML Yee stencil. Importing this does not load CUDA."""

from pathlib import Path

import numpy as np


def compile_kernels(*, absorbing=False, wide=False, optimized=False, compact=False, weighted=False):
    """Compile for the current device via CuPy/NVRTC and resolve both symbols."""
    import cupy as cp

    source = Path(__file__).with_name("yee.cu").read_text(encoding="utf-8")
    if wide:
        source = "#define TUBE_X4\n" + source
    if weighted:
        source = "#define TUBE_WEIGHTED\n" + source
    if optimized:
        source = "#define TUBE_PACKED\n" + source
    if compact:
        source = "#define TUBE_X_INVARIANT\n" + source
    module = cp.RawModule(code=source, backend="nvrtc", options=("--std=c++14",))
    prefix = "update_pml_" if absorbing else "update_"
    return module.get_function(prefix + "h"), module.get_function(prefix + "e")


class CudaStepper:
    """Enqueue in-place half steps on the calling thread's current CuPy stream.

    The owner must keep the same device and stream for successive half steps
    or explicitly order streams using events. Synchronize before timing or
    inspecting results. No host copies or full-volume work buffers are used.
    """

    def __init__(self, e, h, inv_eps, forward, backward, *, layers=None, bonds=None,
                 optimized=False, compact=False, block=None):
        import cupy as cp

        self._get_device = cp.cuda.runtime.getDevice
        self._device = self._get_device()
        if not isinstance(e, cp.ndarray) or e.ndim != 4 or e.shape[0] != 3:
            raise ValueError("e must be a CuPy array of shape (3, nx, ny, nz)")
        shape = e.shape[1:]
        if min(shape) < 1:
            raise ValueError("grid dimensions must be positive")
        forward, backward = tuple(forward), tuple(backward)
        if len(forward) != 3 or len(backward) != 3:
            raise ValueError("expected three forward and three backward metrics")

        def check(name, a, expected):
            if not isinstance(a, cp.ndarray) or a.dtype != cp.float32:
                raise TypeError(f"{name} must be a float32 CuPy array")
            if a.device.id != self._device:
                raise ValueError(f"{name} is not on the current device")
            if a.shape != expected or not a.flags.c_contiguous:
                raise ValueError(f"{name} must be C-contiguous with shape {expected}")

        if optimized and e.size >= 2**32:
            raise ValueError("packed CUDA indexing needs 3*volume < 2^32")
        for name, a in (("e", e), ("h", h), ("inv_eps", inv_eps)):
            if compact and name == "inv_eps":
                if not optimized or a.shape != e.shape or a.strides[1] != 0:
                    raise ValueError("compact material requires an x-broadcast section")
                check(name, a[:, 0], (3, *shape[1:]))
                continue
            check(name, a, e.shape)
        for name, metrics in (("forward", forward), ("backward", backward)):
            for axis, a in enumerate(metrics):
                check(f"{name}[{axis}]", a, (shape[axis],))

        # Contiguous pointer ranges suffice. Aliasing a write with a stencil
        # input would cause a race between cells in the same launch.
        _reject_overlap(e, h)
        for field in (e, h):
            for buf in (inv_eps[:,0] if compact else inv_eps, *forward, *backward):
                _reject_overlap(field, buf)

        # CUDA thread order z, y, x. Hold warp width and threads/block fixed.
        if block is not None and (not isinstance(block, tuple)
                or any(type(k) is not int for k in block)
                or block not in ((32, 4, 2), (32, 2, 4))):
            raise ValueError("supported CUDA blocks: (32, 4, 2) or (32, 2, 4)")
        self._block = (32, 4, 2) if block is None else block
        self._grid = tuple((n + k - 1) // k for n, k in zip(shape[::-1], self._block))
        if max(self._grid[1:]) > 65535 or max(shape) > 0xFFFFFFFF:
            raise ValueError("grid exceeds CUDA launch or index limits")
        dims = tuple(np.uint32(n) for n in shape)
        self._h_args = (h, e, *forward, *dims)
        self._e_args = (e, h, inv_eps, *backward, *dims)
        if layers is not None:
            def slab_args(table):
                args = []
                for axis, coeff in enumerate(table):
                    m = coeff.shape[1] // 2
                    check("PML coefficients", coeff, (2, 2*m))
                    area = shape[(axis+1) % 3]*shape[(axis+2) % 3]
                    history = cp.zeros((2, 2*m, area), dtype=cp.float32)
                    args.extend((history, coeff, np.uint32(m)))
                return tuple(args)
            self._h_args += slab_args(layers[0])
            self._e_args += slab_args(layers[1])
        weighted = bonds is not None and bonds.ndim == 2
        if bonds is not None:
            check("x bonds", bonds, (2, shape[0]) if weighted else (shape[0],))
            for field in (e, h):
                _reject_overlap(field, bonds)
            self._h_args += (bonds,)
            self._e_args += (bonds,)
        self._h_kernel, self._e_kernel = compile_kernels(
            absorbing=layers is not None, wide=bonds is not None, optimized=optimized,
            compact=compact, weighted=weighted)

    def _launch(self, kernel, args):
        if self._get_device() != self._device:
            raise RuntimeError("restore the stepper's CUDA device before launching")
        kernel(self._grid, self._block, args)

    def update_h(self):
        """H[n-1/2] -> H[n+1/2] using forward differences of E[n]."""
        self._launch(self._h_kernel, self._h_args)

    def update_e(self):
        """E[n] -> E[n+1] using backward differences of H[n+1/2]."""
        self._launch(self._e_kernel, self._e_args)


def _reject_overlap(a, b):
    if a.data.ptr < b.data.ptr + b.nbytes and b.data.ptr < a.data.ptr + a.nbytes:
        raise ValueError("writable field buffers must not overlap other arrays")
