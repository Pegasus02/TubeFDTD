"""Propagate one periodic vacuum mode and check its discrete phase on the CPU."""
import numpy as np

from tube_fdtd import C0, Grid, Solver
from tube_fdtd.monitors import Spectrum


def main():
    dx = 50e-9  # metres
    nx = 32
    grid = Grid([dx] * nx, [dx] * 6, [dx] * 4, x_order=4, x_closure="consistent")
    solver = Solver(grid, backend="numpy")

    # One wavelength across x. The fourth-order stencil modifies the wavenumber.
    q = 2 * np.pi / nx
    k = 2 * np.sin(q / 2) * (1 + np.sin(q / 2)**2 / 6) / dx
    omega_dt = 2 * np.arcsin(C0 * grid.dt * k / 2)
    frequency = omega_dt / (2 * np.pi * grid.dt)
    phase = q * np.arange(nx)

    def fields(n):
        # Ey at (i, n) and Z0 Hz at (i + 1/2, n - 1/2).
        return (np.cos(phase - n * omega_dt),
                np.cos(phase + q / 2 - (n - 0.5) * omega_dt))

    ey, hz = fields(0)
    solver.e[1] = ey[:, None, None]
    solver.h[2] = hz[:, None, None]
    plane = Spectrum(grid, (slice(8, 9), slice(0, 5), slice(0, 3)), [frequency])
    solver.step(96, monitors=(plane,))

    ey, hz = fields(solver.steps)
    error = max(np.max(np.abs(solver.e[1] - ey[:, None, None])),
                np.max(np.abs(solver.h[2] - hz[:, None, None])))
    flux = plane.flux(axis=0)[0]
    print(f"{solver.steps} steps, dt = {grid.dt:.6e} s, f = {frequency / 1e12:.3f} THz")
    print(f"Max absolute error in Ey and Z0 Hz = {error:.3e} V/m")
    print(f"Signed +x spectral flux through the sampled patch = {flux:.6e} W s^2")
    if not (error < 1e-11 and np.isfinite(flux) and flux > 0):
        raise RuntimeError("Periodic wave check failed")


if __name__ == "__main__":
    main()
