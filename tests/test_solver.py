"""Small deterministic checks for an installed package."""
from importlib.resources import files
import os
import unittest

import numpy as np

from tube_fdtd import C0, Grid, PML, Solver
from tube_fdtd.monitors import FluxBox, Spectrum, Z0, scattering
from tube_fdtd.panel import PanelSpectrum, panel_weights, share_panel_weights


class SolverTests(unittest.TestCase):
    def test_kernel_resource(self):
        source = files("tube_fdtd").joinpath("yee.cu").read_text(encoding="utf-8")
        for name in ("update_e", "update_h", "update_pml_e", "update_pml_h"):
            self.assertIn(f"void {name}(", source)

    def test_periodic_impulse(self):
        dx = 45e-9
        grid = Grid([dx] * 5, [dx], [dx])
        sim = Solver(grid, eps_r=2.0)
        sim.e[1, 0] = 1
        sim.step()
        s = C0 * grid.dt / dx
        a = s**2 / 2
        np.testing.assert_allclose(sim.h[2, :, 0, 0], [s, 0, 0, 0, -s], atol=1e-15, rtol=0)
        np.testing.assert_allclose(sim.e[1, :, 0, 0], [1-2*a, a, 0, 0, a], atol=1e-15, rtol=0)

    def test_staggered_spectra_and_closed_flux(self):
        grid = Grid(*([40e-9] * 6 for _ in range(3)))
        sim = Solver(grid)
        sim.e[1] = 1
        sim.h[2] = 1  # Z0 H
        f = np.array([180e12, 205e12])
        plane = Spectrum(grid, (slice(2, 3),) * 3, f)
        box = FluxBox(grid, (slice(1, 5),) * 3, f)
        sim.step(19, monitors=(plane, box))
        e, h = plane.result()
        n = np.arange(1, sim.steps + 1)

        def integral(steps):
            return np.exp(2j * np.pi * np.outer(f, steps * grid.dt)).sum(axis=1) * grid.dt

        np.testing.assert_allclose(e[:, 1, 0, 0, 0], integral(n), rtol=1e-13)
        np.testing.assert_allclose(h[:, 2, 0, 0, 0], integral(n - 0.5) / Z0, rtol=1e-13)
        # A uniform +x field crosses the two x faces with opposite outward signs.
        faces, net = box.result(plane.flux(0) * 9)
        np.testing.assert_allclose(faces[0], -1, atol=1e-13, rtol=0)
        np.testing.assert_allclose(faces[1], 1, atol=1e-13, rtol=0)
        np.testing.assert_allclose(net, 0, atol=1e-13)

    def test_scattering_phase_and_power(self):
        t, r, T, R = scattering([2j], [1], [1j * np.sqrt(3)])
        np.testing.assert_allclose(t, np.sqrt(3) / 2)
        np.testing.assert_allclose(r, -0.5j)
        np.testing.assert_allclose(T + R, 1, atol=1e-15, rtol=0)
        with self.assertRaises(ValueError):
            scattering([0], [1], [1])

    def test_panel_coefficients_at_block_boundary(self):
        f = np.array([199.75e12, 200e12, 200.25e12])
        dt = 5e-17
        moments, poly, phase, _ = panel_weights(f, dt, 281)
        for k in (0, 255, 256, 280):
            weights = poly @ (moments[k] * 1j**(np.arange(poly.shape[1]) % 2))
            for index, (offset, scale) in enumerate(((1, 4), (0.5, 2 * Z0))):
                actual = weights * phase[k // 256, :, index]
                expected = np.exp(2j * np.pi * f * dt * (k + offset)) * dt / scale
                np.testing.assert_allclose(actual, expected, rtol=5e-14, atol=0)

    @unittest.skipUnless(os.environ.get("TUBEFDTD_TEST_CUDA") == "1",
                         "set TUBEFDTD_TEST_CUDA=1 on an idle CUDA device")
    def test_cuda_shared_panels(self):
        grid = Grid([40e-9] * 18, [35e-9] * 9, [30e-9] * 7,
                    x_order=4, x_closure="consistent")
        sim = Solver(grid, backend="cuda", optimized=True, pml=PML((3, 2, 2)))
        sim.e[1, 8, 4, 3] = 1
        f = np.array([200e12, 200.25e12])

        def panels():
            return [PanelSpectrum(grid, (slice(i, i+1), slice(2, 6), slice(2, 4)), band, 273)
                    for i, band in ((6, f), (10, f), (10, f[::-1]))]

        original, shared = panels(), panels()
        self.assertEqual(share_panel_weights(sim, shared), 2)
        for stop in (17, 256, 273):
            sim.step(stop - sim.steps, monitors=original + shared)
            sim.synchronize()
            for a, b in zip(original, shared):
                for expected, actual in zip(a.result(), b.result()):
                    self.assertEqual(actual.dtype, np.complex128)
                    self.assertGreater(np.linalg.norm(expected), 0)
                    np.testing.assert_array_equal(actual, expected)


if __name__ == "__main__":
    unittest.main()
