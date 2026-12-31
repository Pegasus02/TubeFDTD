//! Select a time-domain Yee plane or a frequency-domain monitor plane.
//! The UI and both export formats consume the same sample positions and values.
use super::{Frame, Point, Selection, Slice, COMPONENTS, UV, Z0};

fn offset(component: usize, axis: usize, spectral: bool) -> f64 {
    if spectral || (component < 3) == (axis == component % 3) {
        0.5
    } else {
        0.0
    }
}

impl Selection {
    pub(super) fn slice(self, data: &Frame) -> Slice {
        let mon = &data.monitors[self.monitor];
        let (normal, shape, base, field) = if self.spectral {
            (mon.axis, mon.shape, mon.start, &mon.field)
        } else {
            (self.normal, data.n, [0; 3], &data.field)
        };
        let magnetic = self.component >= 3;
        let [u, v] = UV[normal];
        let size = [shape[u], shape[v]];
        let mut points = Vec::with_capacity(size[0] * size[1]);
        let mut peak = 0.0f64;
        let mut local = [0; 3];
        if !self.spectral {
            local[normal] = self.layer;
        }
        let values = &field[usize::from(magnetic)];
        let a = self.component % 3;
        let c = if self.spectral { self.freq * 3 + a } else { a };
        for y in 0..size[1] {
            local[v] = y;
            for x in 0..size[0] {
                local[u] = x;
                let at = (0..3).fold(c, |n, i| n * shape[i] + local[i]);
                let ijk = std::array::from_fn(|i| local[i] + base[i]);
                let xyz = std::array::from_fn(|i| {
                    data.origin[i]
                        + data.pitch[i] * (ijk[i] as f64 + offset(self.component, i, self.spectral))
                });
                let (re, im, value) = if self.spectral {
                    let (r, j) = (values[at * 2], values[at * 2 + 1]);
                    let value = match self.projection {
                        0 => Some(r.hypot(j)),
                        1 => Some(r),
                        2 => Some(j),
                        _ if r == 0. && j == 0. => None,
                        _ => Some(j.atan2(r)),
                    };
                    (r, Some(j), value)
                } else {
                    let r = if (3..6).contains(&self.component) {
                        values[at] / Z0
                    } else {
                        values[at]
                    };
                    (r, None, Some(r))
                };
                peak = peak.max(value.unwrap_or(0.).abs());
                points.push(Point {
                    ijk,
                    xyz,
                    re,
                    im,
                    value,
                });
            }
        }
        let unit = match (self.spectral, self.component) {
            (true, 0..=2) => "V·s/m",
            (true, _) => "A·s/m",
            (false, 3..=5) => "A/m",
            (false, _) => "V/m",
        };
        let bound = peak * 10f64.powi(-(self.range as i32));
        let limits = match (self.spectral, self.projection) {
            (true, 0) => [0., bound],
            (true, 3) => [-std::f64::consts::PI, std::f64::consts::PI],
            _ => [-bound, bound],
        };
        let saturated = if self.range == 0 {
            0
        } else {
            points
                .iter()
                .filter(|p| p.value.is_some_and(|v| v.abs() > limits[1]))
                .count()
        };
        Slice {
            size,
            spacing: [data.pitch[u], data.pitch[v]],
            normal,
            points,
            component: COMPONENTS[self.component],
            unit,
            display_unit: if self.spectral && self.projection == 3 {
                "rad"
            } else {
                unit
            },
            limits,
            saturated,
            time: (!self.spectral)
                .then_some((data.steps as f64 - if magnetic { 0.5 } else { 0. }) * data.dt),
            freq: self.spectral.then(|| mon.hz[self.freq]),
        }
    }
}
