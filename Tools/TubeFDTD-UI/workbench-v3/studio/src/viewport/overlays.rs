//! Lightweight annotations over the depth-tested scene and worker material maps.
use super::*;
const GREEN: Color32 = rgb(12, 128, 107);
const ORANGE: Color32 = rgb(193, 93, 25);

/// Only annotate the constrained example while the cut actually crosses it.
/// Free transforms, imported meshes and material images have no inferred wall.
pub(super) fn section_dimensions(p: &egui::Painter, scene: &Value, model: &Model, cam: Camera) {
    if !scene["assembly"].is_object() || model.objects.len() != 4 {
        return;
    }
    let Some(nodes) = scene["nodes"].as_array() else {
        return;
    };
    let Some(tube) = nodes
        .iter()
        .find(|n| n["id"] == "tube" && n["kind"] == "hollow_tube")
    else {
        return;
    };
    let Some(shell) = model.objects.iter().find(|o| o.id == "tube") else {
        return;
    };
    let Some(cap) = model.objects.iter().find(|o| o.id == "cap") else {
        return;
    };
    let g = &tube["geometry"];
    if g["axis"] != "Y" || cam.center[1] < shell.bounds.lo[1] || cam.center[1] >= shell.bounds.hi[1]
    {
        return;
    }
    let tr = &tube["transform"];
    if V::from_json(&tr["scale"], 1.) != V([1.; 3])
        || V::from_json(&tr["rotation_xyzw"], 0.) != V::default()
    {
        return;
    }
    let Some(wall) = g["wall_nm"].as_f64() else {
        return;
    };
    let r = p.clip_rect();
    let c = cam.pos(shell.bounds.center());
    let dx = cam.pos(shell.bounds.hi).x - c.x;
    let ri = dx - (wall * cam.pixels_per_nm) as f32;
    if !r.contains(c) || dx < 42. || ri < 4. {
        return;
    }
    if scene["background"] == "air" && ri > 21. {
        text(p, c, Align2::CENTER_CENTER, "空气", 13., MUTED);
    }
    let edge = c + vec2(dx, 0.);
    let end = edge + vec2(21., -19.);
    if end.x + 76. < r.right() && end.y > r.top() + 12. {
        p.line_segment([edge, end], (1.3, BLUE));
        p.line_segment([c + vec2(ri, 0.), edge], (2.2, BLUE));
        text(
            p,
            end + vec2(5., 0.),
            Align2::LEFT_CENTER,
            format!("{wall} nm"),
            13.,
            BLUE,
        );
    }
    let gap = shell.bounds.lo[2] - cap.bounds.hi[2];
    let top = c + vec2(0., dx);
    let bottom = pos2(c.x, cam.pos(cap.bounds.hi).y);
    let tag = top + vec2(dx + 11., -22.);
    if gap > 0.
        && (gap - scene["assembly"]["external_gap_nm"].as_f64().unwrap_or(-1.)).abs() < 1e-5
        && tag.x + 106. < r.right()
        && r.contains(bottom)
        && cam.center[1] >= cap.bounds.lo[1]
        && cam.center[1] < cap.bounds.hi[1]
    {
        p.line_segment([top, bottom], (2.2, ORANGE));
        p.line_segment([top.lerp(bottom, 0.5), tag], (1.2, ORANGE));
        let label = format!("间隙 {:.3}", gap);
        text(
            p,
            tag + vec2(4., 0.),
            Align2::LEFT_CENTER,
            format!("{} nm", label.trim_end_matches('0').trim_end_matches('.')),
            13.,
            ORANGE,
        );
    }
}

pub(super) fn text(
    p: &egui::Painter,
    at: Pos2,
    align: Align2,
    label: impl ToString,
    sz: f32,
    color: Color32,
) {
    p.text(
        at,
        align,
        label.to_string(),
        FontId::proportional(sz),
        color,
    );
}

pub(super) fn floor(p: &egui::Painter, b: Bounds, cam: Camera) {
    if cam.eye[2].abs() < 0.035 {
        return;
    }
    let c = V([b.center()[0], b.center()[1], b.lo[2]]);
    let step = b.size() / 12.;
    for i in -24..=24 {
        for axis in [0, 1] {
            let a = c + V::unit(axis) * (step * i as f64);
            let d = V::unit(1 - axis) * (step * 24.);
            let alpha = if i % 5 == 0 { 82 } else { 53 };
            p.line_segment(
                [cam.pos(a - d), cam.pos(a + d)],
                (0.9, Color32::from_rgba_unmultiplied(117, 156, 211, alpha)),
            );
        }
    }
}

pub(super) fn triad(p: &egui::Painter, r: Rect, cam: Camera) {
    let len = (r.height() * 0.11).clamp(19., 43.);
    let c = pos2(r.left() + len + 19., r.bottom() - len - 16.);
    for (axis, color) in [rgb(196, 64, 40), GREEN, BLUE].into_iter().enumerate() {
        let d = vec2(cam.u[axis] as f32, -cam.v[axis] as f32);
        if d.length_sq() < 0.08 {
            continue;
        }
        p.line_segment([c, c + d * len], (2.4, color));
        text(
            p,
            c + d * len + d.normalized() * 12.,
            Align2::CENTER_CENTER,
            AXES[axis],
            14.,
            color,
        );
    }
}

fn outline(p: &egui::Painter, b: Bounds, cam: Camera, color: Color32) {
    let q = b.points().map(|v| cam.pos(v));
    for i in 0..8 {
        for j in [1, 2, 4] {
            if i & j == 0 {
                p.line_segment([q[i], q[i + j]], (1.25, color));
            }
        }
    }
}

pub(super) fn section_box(d: Domain, cam: Camera) -> Rect {
    let b = d.bounds();
    Rect::from_two_pos(cam.pos(b.lo), cam.pos(b.hi))
}

pub(super) fn lattice(p: &egui::Painter, d: Domain, cam: Camera, axes: [usize; 3], lines: bool) {
    let r = section_box(d, cam);
    let [i, j, _] = axes;
    if lines {
        for (a, hor) in [(i, true), (j, false)] {
            let px = (d.pitch[a] * cam.pixels_per_nm) as f32;
            if px < 3. || !px.is_finite() {
                continue;
            }
            let offset = if hor {
                p.clip_rect().left() - r.left()
            } else {
                r.bottom() - p.clip_rect().bottom()
            };
            let start = (offset / px).floor().max(0.) as usize;
            let end = d.n[a].min(start.saturating_add(2000));
            for k in start..=end {
                let color = Color32::from_rgba_unmultiplied(
                    69,
                    107,
                    158,
                    if k % 5 == 0 { 100 } else { 58 },
                );
                if hor {
                    p.vline(r.left() + px * k as f32, r.y_range(), (0.9, color));
                } else {
                    p.hline(r.x_range(), r.bottom() - px * k as f32, (0.9, color));
                }
            }
        }
    }
    p.rect_stroke(r, 0, (1., rgb(136, 163, 201)), egui::StrokeKind::Inside);
    text(
        p,
        r.right_bottom() + vec2(0., 3.),
        Align2::RIGHT_TOP,
        format!("{} →", AXES[i]),
        13.,
        MUTED,
    );
    text(
        p,
        r.left_top() - vec2(0., 3.),
        Align2::LEFT_BOTTOM,
        format!("{} ↑", AXES[j]),
        13.,
        MUTED,
    );
}

pub(super) fn material_id(grid: &Grid, mode: usize, idx: [usize; 3]) -> Option<&str> {
    if idx.iter().zip(grid.shape).any(|(i, n)| *i >= n) {
        return None;
    }
    let k = idx[0]
        .checked_mul(grid.shape[1])?
        .checked_add(idx[1])?
        .checked_mul(grid.shape[2])?
        .checked_add(idx[2])?;
    let mat = *grid.data.get(mode)?.get(k)? as usize;
    grid.materials.get(mat).map(String::as_str)
}

pub(super) fn material_texture(
    ctx: &egui::Context,
    g: &Grid,
    mode: usize,
    [i, j, k]: [usize; 3],
    idx: [usize; 3],
) -> Option<egui::TextureHandle> {
    let w = g.shape[i];
    let h = g.shape[j];
    if w.checked_mul(h)? > 16_777_216
        || w > ctx.input(|s| s.max_texture_side)
        || h > ctx.input(|s| s.max_texture_side)
    {
        return None;
    }
    let mut pixels = Vec::with_capacity(w * h);
    let mut q = idx;
    q[k] = idx[k];
    for y in (0..h).rev() {
        q[j] = y;
        for x in 0..w {
            q[i] = x;
            let mat = material_id(g, mode, q)?;
            pixels.push(pigment(mat, false));
        }
    }
    Some(ctx.load_texture(
        "studio-materials",
        egui::ColorImage::new([w, h], pixels),
        egui::TextureOptions::NEAREST,
    ))
}

pub(super) fn crosshair(p: &egui::Painter, d: Domain, cam: Camera, cursor: [usize; 3], off: V) {
    let c = cam.pos(d.at(cursor, off));
    let r = section_box(d, cam);
    let col = Color32::from_rgba_unmultiplied(20, 69, 142, 135);
    p.vline(c.x, r.y_range(), (1., col));
    p.hline(r.x_range(), c.y, (1., col));
    p.circle_stroke(c, 4., (2., BLUE));
}

pub(super) fn physics(
    p: &egui::Painter,
    scene: &Value,
    sel: &str,
    d: Domain,
    cam: Camera,
    axes: Option<[usize; 3]>,
    cursor: [usize; 3],
) -> Vec<(String, Pos2)> {
    let ph = &scene["physics"];
    let mut handles = Vec::new();
    if axes.is_none() {
        outline(p, d.bounds(), cam, rgb(132, 156, 191));
    }
    if sel == "@boundary" || sel == "@grid" {
        let cells = V::from_json(&ph["boundary"]["cpml_cells"], 0.);
        let offset = V(std::array::from_fn(|i| cells[i] * d.pitch[i]));
        let b = d.bounds();
        let limit = Bounds {
            lo: b.lo + offset,
            hi: b.hi - offset,
        };
        if cells.dot(cells) > 0. {
            outline(p, limit, cam, ORANGE);
            if let Some([_, _, k]) = axes {
                let edge = cursor[k] as f64;
                let outer = section_box(d, cam);
                let inner = Rect::from_two_pos(cam.pos(limit.lo), cam.pos(limit.hi));
                let tint = Color32::from_rgba_unmultiplied(237, 146, 44, 52);
                if edge < cells[k] || edge >= d.n[k] as f64 - cells[k] {
                    p.rect_filled(outer, 0, tint);
                } else {
                    for r in [
                        Rect::from_min_max(outer.min, pos2(outer.right(), inner.top())),
                        Rect::from_min_max(pos2(outer.left(), inner.bottom()), outer.max),
                        Rect::from_min_max(pos2(outer.left(), inner.top()), inner.left_bottom()),
                        Rect::from_min_max(inner.right_top(), pos2(outer.right(), inner.bottom())),
                    ] {
                        p.rect_filled(r, 0, tint);
                    }
                }
            }
        }
    }
    if let Some(mon) = ph["monitors"].as_array() {
        for (i, m) in mon.iter().enumerate() {
            let axis = m["axis"].as_u64().unwrap_or(0) as usize;
            if axis > 2 {
                continue;
            }
            let key = format!("@monitor:{i}");
            let mut a = V(std::array::from_fn(|k| {
                d.origin[k] + d.pitch[k] * m["region"][k][0].as_f64().unwrap_or(0.)
            }));
            let mut b = V(std::array::from_fn(|k| {
                d.origin[k] + d.pitch[k] * m["region"][k][1].as_f64().unwrap_or(0.)
            }));
            // DFT samples lie at cell centres. Tangential extents cover whole cells.
            a.0[axis] += d.pitch[axis] * 0.5;
            b.0[axis] = a[axis];
            let proj = axes.is_some_and(|[_, _, k]| cam.center[k] < a[k] || cam.center[k] > b[k]);
            if proj && sel != key {
                continue;
            }
            let h = (axis + 1) % 3;
            let v = (axis + 2) % 3;
            let pt = [
                a,
                a + V::unit(h) * (b[h] - a[h]),
                b,
                a + V::unit(v) * (b[v] - a[v]),
            ]
            .map(|q| cam.pos(q));
            let color = if key == sel { BLUE } else { GREEN };
            if axes.is_none() || axes.is_some_and(|ax| ax[2] == axis) {
                p.add(egui::Shape::convex_polygon(
                    pt.to_vec(),
                    color.gamma_multiply(0.12),
                    (1.6, color),
                ));
            } else {
                p.line_segment([pt[0], pt[2]], (2., color));
            }
            let mut corner = pt[0];
            for at in pt {
                if at.y < corner.y {
                    corner = at;
                }
            }
            p.circle_filled(corner, 4., color);
            text(
                p,
                corner - vec2(0., 5.),
                Align2::CENTER_BOTTOM,
                format!(
                    "{}{}",
                    m["id"].as_str().unwrap_or("监视器"),
                    if proj { " · 投影" } else { "" }
                ),
                12.,
                color,
            );
            handles.push((key, corner));
        }
    }
    if ph["source"]["ijk"].is_array() {
        let src = &ph["source"];
        let idx = std::array::from_fn(|k| src["ijk"][k].as_u64().unwrap_or(0) as usize);
        let mode = match src["component"].as_str() {
            Some("Ex") => 1,
            Some("Ey") => 2,
            Some("Ez") => 3,
            _ => 0,
        };
        let at = cam.pos(d.at(idx, OFFSETS[mode]));
        let proj = axes.is_some_and(|[_, _, k]| idx[k] != cursor[k]);
        if !proj || sel == "@source" {
            let color = if sel == "@source" { BLUE } else { ORANGE };
            p.circle_filled(at, 7., Color32::WHITE);
            p.circle_stroke(at, 7., (2., color));
            p.circle_filled(at, 3., ORANGE);
            text(
                p,
                at + vec2(10., 0.),
                Align2::LEFT_CENTER,
                if proj { "源 · 投影" } else { "源" },
                13.,
                color,
            );
            handles.push(("@source".into(), at));
        }
    }
    handles
}
