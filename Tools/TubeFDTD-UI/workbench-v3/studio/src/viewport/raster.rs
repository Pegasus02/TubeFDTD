//! Orthographic scan conversion shared by the desktop and the home card.
//! A depth/ID buffer determines both visible pixels and the object under the mouse.
//! CSG is evaluated on sorted ray crossings, not via painter order or the solver grid.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Camera {
    pub center: V,
    pub u: V,
    pub v: V,
    pub eye: V,
    pub pixels_per_nm: f64,
    pub anchor: Pos2,
    pub cut: bool,
}
impl Camera {
    pub fn new(
        rect: Rect,
        b: Bounds,
        orbit: [f64; 2],
        axis: Option<[usize; 3]>,
        pan: Vec2,
        zoom: f32,
    ) -> Self {
        let (u, v) = if let Some([i, j, _]) = axis {
            (V::unit(i), V::unit(j))
        } else {
            let (s, c) = orbit[0].sin_cos();
            let (se, ce) = orbit[1].sin_cos();
            (V([c, s, 0.]), V([-s * se, c * se, ce]))
        };
        let eye = u.cross(v);
        let span = b.hi - b.lo;
        let extent = |d: V| d[0].abs() * span[0] + d[1].abs() * span[1] + d[2].abs() * span[2];
        let scale = (rect.width() as f64 / extent(u).max(1e-10))
            .min(rect.height() as f64 / extent(v).max(1e-10));
        Self {
            u,
            v,
            eye,
            center: b.center(),
            anchor: rect.center() + pan,
            pixels_per_nm: scale * zoom as f64,
            cut: axis.is_some(),
        }
    }
    pub fn pos(&self, p: V) -> Pos2 {
        let o = p - self.center;
        self.anchor
            + vec2(
                (o.dot(self.u) * self.pixels_per_nm) as f32,
                (-o.dot(self.v) * self.pixels_per_nm) as f32,
            )
    }
    pub fn world(&self, p: Pos2) -> V {
        let d = p - self.anchor;
        self.center + self.u * (d.x as f64 / self.pixels_per_nm)
            - self.v * (d.y as f64 / self.pixels_per_nm)
    }
    fn screen(&self, p: V) -> [f64; 3] {
        let q = p - self.center;
        [
            self.anchor.x as f64 + q.dot(self.u) * self.pixels_per_nm,
            self.anchor.y as f64 - q.dot(self.v) * self.pixels_per_nm,
            q.dot(self.eye) * self.pixels_per_nm,
        ]
    }
}

fn blend(c: Color32, d: Color32, t: f64) -> Color32 {
    let f = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * t.clamp(0., 1.)).round() as u8;
    rgb(f(c.r(), d.r()), f(c.g(), d.g()), f(c.b(), d.b()))
}

fn illuminate(base: Color32, n: V) -> Color32 {
    let light = V([-0.62, 0.78, 0.71]).normal();
    let glint = V([-0.08, 0.93, 0.35]).normal();
    let d = n.dot(light);
    let c = if d > 0.25 {
        blend(base, Color32::WHITE, (d - 0.25) * 0.68)
    } else {
        blend(base, rgb(5, 38, 76), (0.25 - d) * 0.47)
    };
    blend(c, Color32::WHITE, n.dot(glint).max(0.).powi(30) * 0.31)
}

#[derive(Clone, Copy)]
struct Pixel {
    depth: f32,
    object: u16,
    color: Color32,
    normal: [i8; 3],
}
const EMPTY: u16 = u16::MAX;
impl Default for Pixel {
    fn default() -> Self {
        Self {
            depth: f32::NEG_INFINITY,
            object: EMPTY,
            color: Color32::TRANSPARENT,
            normal: [0; 3],
        }
    }
}
fn normal_code(n: V) -> [i8; 3] {
    n.0.map(|v| (v * 100.) as i8)
}

/// Half-open (top, left) fill convention. A ray crossing a common triangle edge
/// contributes exactly once; sharing diagonals never creates cracks in sections.
fn scan(
    face: [V; 3],
    cam: Camera,
    w: usize,
    h: usize,
    mut emit: impl FnMut(usize, f32),
) -> Option<V> {
    let mut q = face.map(|v| cam.screen(v));
    let det = (q[1][0] - q[0][0]) * (q[2][1] - q[0][1]) - (q[2][0] - q[0][0]) * (q[1][1] - q[0][1]);
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let slope = ((q[1][2] - q[0][2]) * (q[2][1] - q[0][1])
        - (q[2][2] - q[0][2]) * (q[1][1] - q[0][1]))
        / det;
    let n = (face[1] - face[0]).cross(face[2] - face[0]).normal();
    let n = if n.dot(cam.eye) < 0. { n * (-1.) } else { n };
    q.sort_unstable_by(|a, b| a[1].total_cmp(&b[1]));
    let row = |v: f64| ((v - 0.5).ceil() as usize).min(h);
    let y0 = row(q[0][1]);
    let y1 = row(q[2][1]);
    for y in y0..y1 {
        let py = y as f64 + 0.5;
        let at = |a: [f64; 3], b: [f64; 3]| {
            let f = (py - a[1]) / (b[1] - a[1]);
            [a[0] + f * (b[0] - a[0]), a[2] + f * (b[2] - a[2])]
        };
        let a = at(q[0], q[2]);
        let b = if py < q[1][1] {
            at(q[0], q[1])
        } else {
            at(q[1], q[2])
        };
        let x0 = ((a[0].min(b[0]) - 0.5).ceil() as usize).min(w);
        let x1 = ((a[0].max(b[0]) - 0.5).ceil() as usize).min(w);
        let mut z = a[1] + (x0 as f64 + 0.5 - a[0]) * slope;
        for x in x0..x1 {
            if (z as f32).is_finite() {
                emit(y * w + x, z as f32);
            }
            z += slope;
        }
    }
    Some(V([n.dot(cam.u), n.dot(cam.v), n.dot(cam.eye)]))
}

#[derive(Clone, Copy)]
struct Hit {
    link: u32,
    depth: f32,
    part: u16,
    face: u32,
}

fn complex(
    obj: &Object,
    id: u16,
    cam: Camera,
    w: usize,
    h: usize,
    pixels: &mut [Pixel],
) -> Result<(), String> {
    let mut heads = vec![u32::MAX; w * h];
    let mut hits = Vec::new();
    let mut normals = Vec::new();
    for (part, faces) in obj.pieces.iter().enumerate() {
        for &face in faces {
            let slot = normals.len() as u32;
            let n = scan(face, cam, w, h, |idx, z| {
                if cam.cut && z < 0. {
                    return;
                }
                if hits.len() >= 8_000_000 {
                    return;
                }
                hits.push(Hit {
                    link: heads[idx],
                    depth: z,
                    part: part as u16,
                    face: slot,
                });
                heads[idx] = (hits.len() - 1) as u32;
            });
            if hits.len() >= 8_000_000 {
                return Err(format!("{} 布尔预览超限，请缩小视图", obj.id));
            }
            if let Some(n) = n {
                normals.push((normal_code(n), illuminate(obj.color, n)));
            }
        }
    }
    let mut ray: Vec<Hit> = Vec::new();
    let mut state = vec![false; obj.pieces.len()];
    for (idx, mut link) in heads.into_iter().enumerate() {
        if link == u32::MAX {
            continue;
        }
        ray.clear();
        state.fill(false);
        while link != u32::MAX {
            let e = hits[link as usize];
            ray.push(e);
            link = e.link;
        }
        if cam.cut {
            for e in &ray {
                state[e.part as usize] ^= true;
            }
            if obj.expr.inside(&state) {
                pixels[idx] = Pixel {
                    depth: 0.,
                    object: id,
                    color: obj.color,
                    normal: [0; 3],
                };
            }
        } else {
            ray.sort_unstable_by(|a, b| b.depth.total_cmp(&a.depth));
            let mut k = 0;
            while k < ray.len() {
                let hit = ray[k];
                if hit.depth < pixels[idx].depth {
                    break;
                }
                // Apply all changes at a shared surface as one event.
                while k < ray.len() && (ray[k].depth - hit.depth).abs() <= 1e-4 {
                    state[ray[k].part as usize] ^= true;
                    k += 1;
                }
                if obj.expr.inside(&state) {
                    let (normal, color) = normals[hit.face as usize];
                    pixels[idx] = Pixel {
                        depth: hit.depth,
                        object: id,
                        color,
                        normal,
                    };
                    break;
                }
            }
        }
    }
    Ok(())
}

pub(super) struct Raster {
    pub size: [usize; 2],
    pub data: Vec<Color32>,
    pub ids: Vec<u16>,
    pub issue: Option<String>,
}
impl Raster {
    pub fn new(
        model: &Model,
        mut cam: Camera,
        rect: Rect,
        pixels_per_point: f32,
        selected: &str,
    ) -> Self {
        let w = (rect.width() * pixels_per_point).ceil().clamp(1., 2560.) as usize;
        let h = (rect.height() * pixels_per_point).ceil().clamp(1., 2160.) as usize;
        let f = (w as f32 / rect.width().max(1.)).min(h as f32 / rect.height().max(1.));
        cam.anchor = ((cam.anchor - rect.min) * f).to_pos2();
        cam.pixels_per_nm *= f as f64;
        if cam.cut {
            // A cut exactly at a box boundary belongs to the +axis side.
            // Express the nudge in subpixel units to avoid affecting nearby faces.
            let axis = V(cam.eye.0.map(f64::abs));
            cam.center = cam.center + axis * (1e-7 / cam.pixels_per_nm);
        }
        let mut pixels = vec![Pixel::default(); w * h];
        let mut issue = None;
        let mut parity = if cam.cut {
            vec![0_u8; w * h]
        } else {
            Vec::new()
        };
        for (i, obj) in model.objects.iter().enumerate() {
            if i >= EMPTY as usize {
                issue = Some("对象过多，显示已中止".into());
                break;
            }
            let id = i as u16;
            if obj.pieces.len() > 1 {
                if let Err(e) = complex(obj, id, cam, w, h, &mut pixels) {
                    issue = Some(e);
                }
                continue;
            }
            if cam.cut {
                let mut changed = Vec::new();
                for &face in &obj.pieces[0] {
                    scan(face, cam, w, h, |idx, z| {
                        if z >= 0. {
                            if parity[idx] == 0 {
                                changed.push(idx);
                            }
                            parity[idx] = if parity[idx] == 1 { 2 } else { 1 };
                        }
                    });
                }
                for idx in changed {
                    if parity[idx] == 1 {
                        pixels[idx] = Pixel {
                            depth: 0.,
                            object: id,
                            color: obj.color,
                            normal: [0; 3],
                        };
                    }
                    parity[idx] = 0;
                }
            } else {
                for &face in &obj.pieces[0] {
                    let n = (face[1] - face[0]).cross(face[2] - face[0]).normal();
                    let n = if n.dot(cam.eye) < 0. { n * (-1.) } else { n };
                    let n = V([n.dot(cam.u), n.dot(cam.v), n.dot(cam.eye)]);
                    let color = illuminate(obj.color, n);
                    let normal = normal_code(n);
                    scan(face, cam, w, h, |idx, z| {
                        if z >= pixels[idx].depth {
                            pixels[idx] = Pixel {
                                depth: z,
                                object: id,
                                color,
                                normal,
                            };
                        }
                    });
                }
            }
        }
        let active = model
            .objects
            .iter()
            .map(|o| o.family.contains(selected))
            .collect::<Vec<_>>();
        let mut data = pixels.iter().map(|p| p.color).collect::<Vec<_>>();
        let radius = (f * 0.95).round().clamp(1., 4.) as isize;
        for (i, &p) in pixels.iter().enumerate() {
            if p.object == EMPTY {
                continue;
            }
            let x = i % w;
            let y = i / w;
            let split = |q: Pixel| {
                p.object != q.object
                    || (!cam.cut
                        && ((q.depth - p.depth).abs() > 18.
                            || (p.normal[0] as i16 - q.normal[0] as i16).abs() > 45
                            || (p.normal[1] as i16 - q.normal[1] as i16).abs() > 45
                            || (p.normal[2] as i16 - q.normal[2] as i16).abs() > 45))
            };
            if (x > 0 && split(pixels[i - 1]))
                || (x + 1 < w && split(pixels[i + 1]))
                || (y > 0 && split(pixels[i - w]))
                || (y + 1 < h && split(pixels[i + w]))
            {
                if active[p.object as usize] {
                    for dy in -radius..=radius {
                        for dx in -radius..=radius {
                            let nx = (x as isize + dx) as usize;
                            let ny = (y as isize + dy) as usize;
                            if nx < w && ny < h && dx * dx + dy * dy <= radius * radius {
                                data[ny * w + nx] = BLUE;
                            }
                        }
                    }
                } else if data[i] != BLUE {
                    data[i] = blend(p.color, rgb(17, 64, 113), 0.56);
                }
            }
        }
        Self {
            size: [w, h],
            data,
            ids: pixels.iter().map(|p| p.object).collect(),
            issue,
        }
    }
}

pub(super) struct Rendered {
    pub key: u64,
    pub texture: egui::TextureHandle,
    ids: Vec<u16>,
    pub issue: Option<String>,
}
impl Rendered {
    pub fn new(ctx: &egui::Context, key: u64, r: Raster) -> Self {
        let image = egui::ColorImage::new(r.size, r.data);
        let texture = ctx.load_texture("studio-viewport", image, egui::TextureOptions::LINEAR);
        Self {
            texture,
            key,
            ids: r.ids,
            issue: r.issue,
        }
    }
    pub fn pick<'a>(&self, model: &'a Model, rect: Rect, p: Pos2) -> Option<&'a Object> {
        let [w, h] = self.texture.size();
        let x = (((p.x - rect.min.x) / rect.width()) * w as f32) as usize;
        let y = (((p.y - rect.min.y) / rect.height()) * h as f32) as usize;
        if x >= w || y >= h {
            return None;
        }
        model.objects.get(self.ids[y * w + x] as usize)
    }
}
