"""Optional bounded host readout of completed spectra, without sampling changes."""
from pathlib import Path
from operator import index
import numpy as np
from .monitors import Spectrum, _denominator, scattering


def _ready(m):
    if not m.count or getattr(m, "_pending", 0) or getattr(m, "_points", 0):
        raise ValueError("finish sampling or explicitly flush before readout")
    shape = (len(m.frequencies_hz), 3, *m.shape)
    if m._e.shape != shape or m._h.shape != shape:
        raise ValueError("incomplete monitor arrays")


def write_fields(m, directory, label, *, chunk_bytes=8 << 20):
    """Write two exclusive C-order .npy files. Return the largest host tile.

    Files are new. Treat an interrupted export as incomplete until the caller
    records checksums for both. Never flatten a strided device view by copying.
    """
    _ready(m)
    if not label or not label.isidentifier():
        raise ValueError("need a monitor identifier")
    paths = [Path(directory) / (label + "_" + x + ".npy") for x in "EH"]
    xp = m._solver.xp
    size = index(chunk_bytes)
    for path, a in zip(paths, (m._e, m._h)):
        if path.exists():
            raise FileExistsError(path)
        if size < a.itemsize or not a.flags.c_contiguous or a.dtype != np.complex128:
            raise ValueError("expected contiguous complex128 and room for one element")
    peak = 0
    for path, a in zip(paths, (m._e, m._h)):
        flat = a.reshape(-1)
        n = size // a.itemsize
        with path.open("xb") as stream:
            np.lib.format.write_array_header_1_0(stream, dict(
                descr=a.dtype.str, fortran_order=False, shape=a.shape))
            for start in range(0, flat.size, n):
                tile = flat[start:start+n]
                host = tile if xp is np else xp.asnumpy(tile)
                if not np.isfinite(host).all():
                    raise FloatingPointError("nonfinite spectrum in " + path.name)
                peak = max(peak, host.nbytes)
                host.tofile(stream)
                del host
    return peak


def _chunks(m, block):
    """Reuse the established weighted projection on whole spatial slices."""
    _ready(m)
    block = index(block)
    if block < 1:
        raise ValueError("frequency block must be positive")
    for i in range(0, len(m.frequencies_hz), block):
        k = slice(i, i+block)
        v = Spectrum(m.grid, m.region, m.frequencies_hz[k])
        v._solver, v.first_step, v.count = m._solver, m.first_step, m.count
        v._e, v._h = m._e[k], m._h[k]
        yield k, v


def directional_data(obs, pulse, profiles, *, bins=1):
    """Matched bidirectional ports in a fixed +x basis. Never rotate the reference phase.

    Expects the nominal port aperture (remove guard pixels beforehand).
    The input/output names refer to the left/right physical planes.
    """
    obs._check_layout()
    left, right, faces = obs.incoming, obs.outgoing, obs.box.faces
    f = left.frequencies_hz
    if pulse.direction not in (-1, 1) or len(faces) != 6:
        raise ValueError("need a signed x launch and six box faces")
    i, j = left.region[0].start, right.region[0].start
    if not (i < faces[0].region[0].start <= faces[1].region[0].start < j
            and (pulse.ix < i if pulse.direction == 1 else pulse.ix > j)):
        raise ValueError("source must be upstream of the two ports and box")
    if (not left.count or pulse.first_step != 0 or pulse._bound is None
            or pulse.count != left.count or pulse._bound.steps != pulse.count
            or any(m.first_step != 1 or m.count != pulse.count or
                   m._solver is not pulse._bound for m in (left, right, obs.wall, *faces))
            or any(not np.array_equal(m.frequencies_hz, f) for m in (right, *faces))):
        raise ValueError("expected matching full integration windows")
    if len(profiles) != 2 or any(np.shape(p) != (len(f), 3, *left.shape) for p in profiles):
        raise ValueError("need one transverse E,H pair per frequency")
    def port(m):
        parts = [v.modes(0, profiles[0][k], profiles[1][k]) for k, v in _chunks(m, bins)]
        return tuple(np.concatenate(q) for q in zip(*parts))
    a, b = port(left)
    u, v = port(right)
    direct = pulse.direction == 1
    incident = a if direct else v
    t, r, T, R = scattering(incident, b if direct else u, u if direct else b)
    drive = pulse.spectrum(f, pulse.count)
    power = _denominator(abs(drive)**2, f.shape, positive=True)
    outward = np.stack([(1 if l % 2 else -1) * np.concatenate(
        [part.flux(l // 2, closed=True) for _, part in _chunks(m, bins)])
        for l, m in enumerate(faces)]) / power
    return dict(frequency_hz=f.copy(), a_in=a, b_in=b, a_out=u, b_out=v,
                source_spectrum=drive, source_power=power,
                incident_ratio=abs(incident)**2/power, t=t, r=r, T=T, R=R,
                outward=outward, residual=outward.sum(axis=0))
