use super::*;
use crate::{
    project::{immutable, io, sha},
    Result,
};
use std::io::Write;

pub(super) fn write(dir: &Path, data: &Frame, view: Selection, s: &Slice) -> Result<()> {
    let [w, h] = s.size;
    let mut csv = b"i,j,k,x_nm,y_nm,z_nm,real,imaginary,value\n".to_vec();
    let optional = |x: Option<f64>| x.map(|v| v.to_string()).unwrap_or_default();
    for p in &s.points {
        let [i, j, k] = p.ijk;
        let [x, y, z] = p.xyz;
        writeln!(
            csv,
            "{i},{j},{k},{x},{y},{z},{},{},{}",
            p.re,
            optional(p.im),
            optional(p.value)
        )
        .map_err(io)?;
    }
    let mut rgb = Vec::with_capacity(w * h * 3);
    for row in s.points.chunks_exact(w).rev() {
        for p in row {
            rgb.extend_from_slice(&color(p.value, s.limits).to_array()[..3]);
        }
    }
    let mut image = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut image, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(io)?;
        writer.write_image_data(&rgb).map_err(io)?;
        writer.finish().map_err(io)?;
    }
    let mut flux = b"monitor_index,frequency_hz,flux_W_s2\n".to_vec();
    for (idx, m) in data.monitors.iter().enumerate() {
        for (f, v) in m.hz.iter().zip(&m.flux) {
            writeln!(flux, "{idx},{f},{v}").map_err(io)?;
        }
    }
    let metadata = json!({
        "run_id": data.id,
        "input_sha256": data.input_hash,
        "engine": data.engine,
        "precision": data.precision,
        "monitors": data.monitors.iter().map(|m| &m.name).collect::<Vec<_>>(),
        "selection": {
            "domain": if view.spectral { "spectrum" } else { "time" },
            "component": s.component,
            "normal": AXIS[s.normal],
            "monitor_index": view.spectral.then_some(view.monitor),
            "projection": view.spectral.then_some(PROJECTION[view.projection]),
            "time_s": s.time,
            "frequency_hz": s.freq,
            "unit": s.unit,
            "display_unit": s.display_unit,
            "limits": s.limits,
            "size": s.size
        },
        "files_sha256": {
            "slice.csv": sha(&csv),
            "slice.png": sha(&image),
            "flux.csv": sha(&flux)
        }
    });
    std::fs::create_dir(dir).map_err(io)?;
    immutable(&dir.join("slice.csv"), &csv)?;
    immutable(&dir.join("slice.png"), &image)?;
    immutable(&dir.join("flux.csv"), &flux)?;
    immutable(
        &dir.join("metadata.json"),
        &serde_json::to_vec_pretty(&metadata).map_err(io)?,
    )
}
