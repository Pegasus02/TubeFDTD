"""Synchronized port, wall and box sampling."""
from dataclasses import dataclass, field

import numpy as np

from .monitors import FluxBox, Spectrum, scattering


@dataclass
class Observations:
    """Sample every whole step. Each field's transform retains its own time."""
    incoming: Spectrum
    outgoing: Spectrum
    wall: Spectrum
    box: FluxBox
    _peaks: list = field(default_factory=list, init=False, repr=False)

    def _check_layout(self):
        pin, pout = self.incoming, self.outgoing
        if (pin.shape[0] != 1 or pout.shape[0] != 1
                or pin.region[1:] != pout.region[1:]
                or pin.region[0].start >= pout.region[0].start):
            raise ValueError("expected ordered +x ports with identical transverse windows")
        if self.wall.grid is not pin.grid or len(self.box.faces) != 6:
            raise ValueError("expected a common wall grid and six box faces")
        for plane in (pout, *self.box.faces):
            if (plane.grid is not pin.grid
                    or not np.array_equal(plane.frequencies_hz, pin.frequencies_hz)):
                raise ValueError("ports and box faces must share the grid and frequency order")

    def __post_init__(self):
        self._check_layout()

    def sample(self, solver):
        for monitor in (self.incoming, self.outgoing, self.wall, self.box):
            monitor.sample(solver)
        # Keep two backend scalars per checkpoint, with no volume-sized
        # temporary or per-step host synchronization on CUDA.
        if self.incoming.count == 1 or solver.steps % 100 == 0:
            xp = solver.xp
            self._peaks.append((solver.steps, xp.stack([
                xp.maximum(xp.max(u), -xp.min(u)) for u in (solver.e, solver.h)])))

    def decay(self):
        """Peak |component| over the full grid, first sample and every 100 steps.

        E and Z0 H retain their different sampling times. This trace is a
        field shutdown diagnostic, not an energy, power or stopping rule.
        """
        if not self._peaks:
            raise ValueError("no recorded decay samples")
        xp = self.incoming._solver.xp
        values = xp.stack([p for _, p in self._peaks])
        peaks = values if xp is np else xp.asnumpy(values)
        if not np.isfinite(peaks).all():
            raise FloatingPointError("nonfinite decay history")
        steps = np.array([n for n, _ in self._peaks])
        dt = self.incoming.grid.dt
        return dict(step=steps, e_time_s=steps*dt, h_time_s=(steps-.5)*dt,
                    e_peak=peaks[:, 0], z0h_peak=peaks[:, 1])

    def port_data(self, pulse, profiles):
        """Use the same positive-x basis at both ports for each frequency.

        profiles is a pair of (nf,3,1,ny,nz) SI arrays. Source denominator
        uses the nominal unit-power pulse, not the through or incident port.
        Keep both for checking injection and calibrating paired field spectra.
        """
        self._check_layout()
        monitors = (self.incoming, self.outgoing, self.wall, *self.box.faces)
        if (pulse.direction != 1 or not self.incoming.count or pulse._bound is None
                or pulse.first_step != 0 or pulse.count != self.incoming.count
                or pulse._bound.steps != pulse.count
                or not pulse.ix < self.incoming.region[0].start < self.box.faces[0].region[0].start
                or self.box.faces[1].region[0].start >= self.outgoing.region[0].start
                or any(m.first_step != 1 or m.count != self.incoming.count or
                       m._solver is not pulse._bound for m in monitors)):
            raise ValueError("expected the injected +x solver and a common full window")
        f = self.incoming.frequencies_hz
        if len(profiles) != 2 or any(np.shape(field) != (len(f), 3, *self.incoming.shape)
                                     for field in profiles):
            raise ValueError("need one transverse E,H basis per frequency")
        a, b = self.incoming.modes(0, *profiles)
        c, d = self.outgoing.modes(0, *profiles)
        t, r, T, R = scattering(a, b, c)
        drive = pulse.spectrum(f, self.incoming.count)
        power = abs(drive)**2
        faces, net = self.box.result(power)
        return dict(frequency_hz=f.copy(), a_in=a, b_in=b, a_out=c, b_out=d,
                    source_spectrum=drive, source_power=power, incident_ratio=abs(a)**2/power,
                    t=t, r=r, T=T, R=R, outward=faces, residual=net)
