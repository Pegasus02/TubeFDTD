"""Band interpolation of modal sheets for a finite, measured time trace."""
import numpy as np

from .centered import CenteredPulse


class SampledPulse(CenteredPulse):
    """Real three-mode sheet with seven retarded samples and no periodic wrap.

    mode.frequency_hz is the middle frequency. The inherited Gaussian scale
    is only a nondimensionalization for the parent constructor. The actual
    drive, its time origin and its finite support come from the input table.
    """

    def __init__(self, modes, ix, time_s, signal, steps, **kwargs):
        modes = tuple(modes)
        if len(modes) != 3:
            raise ValueError("need three ascending modes")
        if np.iscomplexobj(signal) or np.iscomplexobj(time_s):
            raise ValueError("real time samples required")
        t = np.array(time_s, dtype=float, copy=True)
        v = np.array(signal, dtype=float, copy=True)
        if (t.ndim != 1 or len(t) < 4 or t.shape != v.shape or not np.any(v)
                or not np.all(np.isfinite(t)) or not np.all(np.isfinite(v))
                or t[-1] <= t[0] or np.any(v[[0, -1]])):
            raise ValueError("uniform finite nonzero signal with zero endpoints required")
        dt = (t[-1]-t[0])/(len(v)-1)
        fc = modes[1].frequency_hz
        lag = 1/(5*fc)
        if (not np.allclose(np.diff(t), dt, rtol=1e-10, atol=0.)
                or .5/dt <= modes[-1].frequency_hz
                or t[0] < 3*lag or t[-1]+3*lag > (steps-1)*modes[1].dt):
            raise ValueError("time samples aliased, irregular or truncated")
        super().__init__(modes, ix, 1/(2*np.pi*(modes[-1].frequency_hz-fc)),
                         steps, center_s=(t[-1]+t[0])/2, **kwargs)
        self.trace_time, self.trace_value, self.trace_dt = t, v, dt
        self.lag = lag
        a = 2*np.pi*lag*np.array([m.frequency_hz for m in modes])
        x = np.cos(a)
        if max(a) >= np.pi or min(abs(np.diff(x))) < 1e-3:
            raise ValueError("degenerate modal filter nodes")
        # Lagrange polynomials on cos(omega*lag), in powers -2..2 of Z.
        kernels = []
        for j in range(3):
            k = np.array([1.])
            for i in range(3):
                if i != j:
                    k = np.convolve(k, [.5, -x[i], .5])/(x[j]-x[i])
            kernels.append(k)
        self._kernels = np.array(kernels)
        self._sin = np.sin(a)
        self._tables = {}

    def waveform(self, t):
        t = np.asarray(t, float)
        keep = (t >= self.trace_time[0]) & (t <= self.trace_time[-1])
        wave = np.zeros_like(t)
        wave[keep] = (np.sinc((t[keep, None]-self.trace_time)/self.trace_dt)
                      @ self.trace_value)
        return wave.item() if not wave.ndim else wave

    def spectrum(self, frequencies_hz, steps):
        t = np.arange(steps)*self.mode.dt
        window = t[(t >= self.trace_time[0]) & (t <= self.trace_time[-1])]
        phase = 2j*np.pi*np.outer(np.atleast_1d(frequencies_hz), window)
        return (np.exp(phase) @ self.waveform(window))*self.mode.dt

    def taps(self, offset):
        phase = self.direction*offset*self.mode.dx*self._beta
        sine = .5*np.sin(phase)/self._sin
        coeff = np.stack([-sine, np.cos(phase), sine], axis=1)
        return np.stack([np.convolve(k, c) for k, c in zip(self._kernels, coeff)], axis=1)

    def weights(self, offset, half_time):
        if half_time not in (0., .5):
            raise ValueError("Yee E/H time origin required")
        if half_time not in self._tables:
            t = (np.arange(self.steps)+half_time)*self.mode.dt
            self._tables[half_time] = self.waveform(t[:, None]-self.lag*np.arange(-3, 4))
        return self._tables[half_time] @ self.taps(offset)
