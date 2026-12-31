use super::*;
use crate::{project::io, Result};
use ab_glyph::{point, Font, FontRef, ScaleFont};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self as stream, BufWriter, Write},
};
use tempfile::NamedTempFile;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Format {
    Slice,
    Detailed,
}

pub(super) fn write(
    dir: &Path,
    data: &Frame,
    view: Selection,
    s: &Slice,
    format: Format,
) -> Result<()> {
    // Render first so that an oversized annotated canvas leaves no output directory.
    let (csv, png, image, mut meta) = match format {
        Format::Slice => (
            "slice.csv",
            "slice.png",
            raw_png(s)?,
            metadata(data, view, s),
        ),
        Format::Detailed => (
            "field.csv",
            "field.png",
            render(data, s, view)?,
            detailed_metadata(data, view, s),
        ),
    };
    fs::create_dir(dir).map_err(|e| format!("请选择可写的新导出目录。{e}"))?;
    let files = &mut meta["files_sha256"];
    files[png] = save(dir, png, |out| out.write_all(&image).map_err(io))?;
    drop(image);
    files[csv] = save(dir, csv, |out| samples(out, data, s, format))?;
    files["flux.csv"] = save(dir, "flux.csv", |out| flux(out, data, format))?;
    if format == Format::Detailed {
        files["config.json"] = save(dir, "config.json", |out| {
            serde_json::to_writer_pretty(out, &data.config).map_err(io)
        })?;
    }
    // Only a fully verified export gets a manifest.
    save(dir, "metadata.json", |out| {
        serde_json::to_writer_pretty(out, &meta).map_err(io)
    })?;
    Ok(())
}

fn samples(out: &mut dyn Write, data: &Frame, s: &Slice, format: Format) -> Result<()> {
    let header = match format {
        Format::Slice => "i,j,k,x_nm,y_nm,z_nm,real,imaginary,value",
        Format::Detailed => "run_id,domain,component,i,j,k,x_nm,y_nm,z_nm,t_s,f_hz,re,im,unit",
    };
    writeln!(out, "{header}").map_err(io)?;
    let optional = |x: Option<f64>| {
        match format {
            Format::Slice => x.map(|v| v.to_string()),
            Format::Detailed => x.map(|v| format!("{v:.16e}")),
        }
        .unwrap_or_default()
    };
    let (t, f) = (optional(s.time), optional(s.freq));
    let domain = if s.time.is_some() { "time" } else { "spectrum" };
    for p in &s.points {
        let [i, j, k] = p.ijk;
        let [x, y, z] = p.xyz;
        match format {
            Format::Slice => writeln!(
                out,
                "{i},{j},{k},{x},{y},{z},{},{},{}",
                p.re,
                optional(p.im),
                optional(p.value)
            ),
            Format::Detailed => writeln!(
                out,
                "{},{domain},{},{i},{j},{k},{x:.16e},{y:.16e},{z:.16e},{t},{f},{:.16e},{},{}",
                data.id,
                s.component,
                p.re,
                optional(p.im),
                s.unit
            ),
        }
        .map_err(io)?;
    }
    Ok(())
}

fn flux(out: &mut dyn Write, data: &Frame, format: Format) -> Result<()> {
    let header = match format {
        Format::Slice => "monitor_index,frequency_hz,flux_W_s2",
        Format::Detailed => "run_id,monitor_id,axis,frequency_hz,flux_w_s2",
    };
    writeln!(out, "{header}").map_err(io)?;
    for (idx, m) in data.monitors.iter().enumerate() {
        for (f, v) in m.hz.iter().zip(&m.flux) {
            match format {
                Format::Slice => writeln!(out, "{idx},{f},{v}"),
                Format::Detailed => writeln!(
                    out,
                    "{},{},+{},{f:.16e},{v:.16e}",
                    data.id, m.name, AXIS[m.axis]
                ),
            }
            .map_err(io)?;
        }
    }
    Ok(())
}

fn metadata(data: &Frame, view: Selection, s: &Slice) -> Value {
    json!({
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
        "files_sha256": {}
    })
}

fn detailed_metadata(d: &Frame, view: Selection, s: &Slice) -> Value {
    let m = &d.monitors[view.monitor];
    let [u, v] = UV[s.normal];
    json!({
        "schema":"tube-studio/export/2.0","run_id":d.id,
        "source":if d.legacy_check.is_some(){"legacy_plane_wave"}else{"tube-result/2.0"},
        "input_sha256": if d.input_hash.is_empty(){None}else{Some(&d.input_hash)},
        "engine":d.engine,"device":d.device,"precision":d.precision,"steps_done":d.steps,"dt_s":d.dt,
        "physical_acceptance":"not_performed",
        "selection":{
            "domain":if view.spectral{"spectrum"}else{"time"},
            "component":s.component,"unit":s.unit,"display_unit":s.display_unit,
            "projection":if view.spectral{PROJECTION[view.projection]}else{"瞬时值"},
            "time_s":s.time,"frequency_hz":s.freq,"monitor_id":view.spectral.then_some(&m.name),
            "plane":PLANES[s.normal],"horizontal_right":AXIS[u],"vertical_up":AXIS[v],
            "fixed_index":s.points[0].ijk[s.normal],"fixed_nm":s.points[0].xyz[s.normal],
            "shape_uv":s.size,"color_limits":s.limits,"saturated_samples":s.saturated
        },
        "sampling":"E(n), H(n-1/2). Spectrum at cell centers, n=1..N, dt exp(+i2πft). Signed flux, no further normalization.",
        "files_sha256":{}
    })
}

// Stream even wide CSV planes without keeping a second copy for verification.
// Hash only the bytes accepted by the file, including partial writes.
struct HashedFile<'a> {
    file: &'a mut File,
    hash: Sha256,
}

impl Write for HashedFile<'_> {
    fn write(&mut self, bytes: &[u8]) -> stream::Result<usize> {
        let n = self.file.write(bytes)?;
        self.hash.update(&bytes[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> stream::Result<()> {
        self.file.flush()
    }
}

fn save(dir: &Path, name: &str, write: impl FnOnce(&mut dyn Write) -> Result<()>) -> Result<Value> {
    let mut temp = NamedTempFile::new_in(dir).map_err(io)?;
    let expected = {
        let mut out = BufWriter::new(HashedFile {
            file: temp.as_file_mut(),
            hash: Sha256::new(),
        });
        write(&mut out)?;
        out.flush().map_err(io)?;
        out.into_inner().map_err(io)?.hash.finalize()
    };
    temp.as_file().sync_all().map_err(io)?;
    let mut actual = Sha256::new();
    stream::copy(&mut temp.reopen().map_err(io)?, &mut actual).map_err(io)?;
    if actual.finalize() != expected {
        return Err(format!("{name} 写入校验失败"));
    }
    temp.persist_noclobber(dir.join(name))
        .map_err(|e| io(e.error))?;
    Ok(Value::String(format!("{expected:x}")))
}

fn raw_png(s: &Slice) -> Result<Vec<u8>> {
    let rgb: Vec<_> = s.pixels().flat_map(|c| [c.r(), c.g(), c.b()]).collect();
    encode_png(s.size, &rgb, None)
}

fn encode_png([w, h]: [usize; 2], rgb: &[u8], description: Option<String>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        if let Some(text) = description {
            enc.set_compression(png::Compression::Fast);
            enc.add_itxt_chunk("Description".into(), text).map_err(io)?;
        }
        let mut writer = enc.write_header().map_err(io)?;
        writer.write_image_data(rgb).map_err(io)?;
        writer.finish().map_err(io)?;
    }
    Ok(out)
}

// Keep the exported picture independent of DPI, window size and hover state.
struct Canvas<'a> {
    font: FontRef<'a>,
    w: usize,
    h: usize,
    rgb: Vec<u8>,
}

impl Canvas<'_> {
    fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, c: Color32) {
        for row in y..y + h {
            let i = 3 * (row * self.w + x);
            self.rgb[i..i + 3 * w]
                .as_chunks_mut::<3>()
                .0
                .fill([c.r(), c.g(), c.b()]);
        }
    }
    fn text(&mut self, x: usize, y: usize, size: f32, c: Color32, text: &str) {
        let font = self.font.as_scaled(size);
        let mut at = point(x as f32, y as f32);
        for ch in text
            .replace('₀', "0")
            .replace('·', "*")
            .replace('²', "^2")
            .chars()
        {
            let id = font.glyph_id(ch);
            let glyph = id.with_scale_and_position(size, at);
            at.x += font.h_advance(id);
            if let Some(outline) = font.outline_glyph(glyph) {
                let start = outline.px_bounds().min;
                outline.draw(|i, j, opacity| {
                    let col = start.x as i32 + i as i32;
                    let row = start.y as i32 + j as i32;
                    if (0..self.w as i32).contains(&col) && (0..self.h as i32).contains(&row) {
                        let base = 3 * (row as usize * self.w + col as usize);
                        for (old, new) in
                            self.rgb[base..base + 3]
                                .iter_mut()
                                .zip([c.r(), c.g(), c.b()])
                        {
                            *old =
                                (*old as f32 * (1. - opacity) + new as f32 * opacity).round() as u8;
                        }
                    }
                });
            }
        }
    }
}

// Use a common physical scale and keep every sample visible. Expand the
// canvas if the finer axis would otherwise need less than a pixel per cell.
pub(super) fn plot_size([nx, ny]: [usize; 2], [dx, dy]: [f64; 2]) -> [usize; 2] {
    let step = dx.min(dy);
    let width = nx as f64 * (dx / step);
    let height = ny as f64 * (dy / step);
    let scale = (980. / width).min(525. / height).max(1.);
    [
        (width * scale).round() as usize,
        (height * scale).round() as usize,
    ]
}

fn render(d: &Frame, s: &Slice, view: Selection) -> Result<Vec<u8>> {
    let [width, height] = plot_size(s.size, s.spacing);
    let w = 1440.max(width.saturating_add(460));
    let h = 900.max(height.saturating_add(375));
    // Long, single-row fields can be small in the solver but very large when
    // drawn with a full-height border. Leave raw slice export available.
    let bytes = w
        .checked_mul(h)
        .and_then(|n| n.checked_mul(3))
        .filter(|&n| n <= 128 << 20)
        .ok_or("带标注图片超过 128 MiB，请取消详细导出，改存原尺寸切片")?;
    let [nx, ny] = s.size;
    let x = 185 + (w - 460 - width) / 2;
    let y = 210 + (h - 375 - height) / 2;
    // Round shared boundaries, not individual cell widths. The origin is
    // bottom left and both ticks and filled cells use the same mapping.
    let x_edge = |i: usize| x + (i * width + nx / 2) / nx;
    let y_edge = |j: usize| y + height - (j * height + ny / 2) / ny;
    let [u, v] = UV[s.normal];
    let fonts = egui::FontDefinitions::default();
    let font = fonts.families[&egui::FontFamily::Proportional]
        .iter()
        .filter_map(|name| fonts.font_data.get(name))
        .find_map(|raw| FontRef::try_from_slice_and_index(raw.font.as_ref(), raw.index).ok())
        .ok_or("导出 PNG 需标注字体")?;
    let mut page = Canvas {
        font,
        w,
        h,
        rgb: vec![255; bytes],
    };
    let name = if view.spectral {
        ["Magnitude", "Real", "Imaginary", "Phase"][view.projection]
    } else {
        "Instantaneous"
    };
    let title = format!(
        "TubeFDTD    /    {}    /    {}   [{}]   /   {}",
        PLANES[s.normal], s.component, s.display_unit, name
    );
    let stamp = if let Some(t) = s.time {
        format!("t = {t:.9e} s")
    } else {
        format!("f = {:.9e} Hz", s.freq.unwrap())
    };
    let pos = format!(
        "{} = {} nm  ({} = {})      /      {} x {} samples     /     {}",
        AXIS[s.normal],
        decimal(s.points[0].xyz[s.normal]),
        INDEX[s.normal],
        s.points[0].ijk[s.normal],
        nx,
        ny,
        d.precision
    );
    page.rect(0, 0, w, 9, BLUE);
    page.text(60, 69, 35., INK, &title);
    page.text(w - 443, 69, 29., BLUE, &stamp);
    page.text(60, 112, 21., MUTED, &format!("Run   {}", d.id));
    page.text(60, 155, 24., INK, &pos);
    if s.saturated > 0 {
        page.text(
            w - 430,
            155,
            21.,
            INK,
            &format!("{} cells outside color scale", s.saturated),
        );
    }
    page.rect(x - 1, y - 1, width + 2, height + 2, INK);
    for (j, row) in s.points.chunks_exact(nx).enumerate() {
        let top = y_edge(j + 1);
        for (i, p) in row.iter().enumerate() {
            let left = x_edge(i);
            page.rect(
                left,
                top,
                x_edge(i + 1) - left,
                y_edge(j) - top,
                color(p.value, s.limits),
            );
        }
    }
    let ticks = |count: usize, pixels: usize, gap: usize| {
        let n = ((pixels - pixels.div_ceil(count)) / gap)
            .min(count - 1)
            .min(8);
        (0..=n).map(move |i| i * (count - 1) / n.max(1))
    };
    for i in ticks(nx, width, 130) {
        let cx = x_edge(i).midpoint(x_edge(i + 1));
        page.rect(cx, y + height, 2, 7, INK);
        page.text(
            cx - 30,
            y + height + 32,
            22.,
            INK,
            &decimal(s.points[i].xyz[u]),
        );
    }
    for j in ticks(ny, height, 30) {
        let cy = y_edge(j).midpoint(y_edge(j + 1));
        page.rect(x - 8, cy, 8, 2, INK);
        page.text(x - 140, cy + 6, 22., INK, &decimal(s.points[j * nx].xyz[v]));
    }
    page.text(x - 140, y - 15, 23., INK, &format!("+{}  [nm]", AXIS[v]));
    page.text(
        x + width / 2 - 38,
        y + height + 64,
        23.,
        INK,
        &format!("+{}  [nm]", AXIS[u]),
    );
    page.text(w - 218, 219, 26., INK, s.display_unit);
    let [lo, hi] = s.limits;
    for row in 0..=432 {
        let f = row as f64 / 432.;
        let value = (1. - f) * hi + f * lo;
        page.rect(w - 218, 247 + row, 28, 1, color(Some(value), s.limits));
        if row % 72 == 0 {
            page.text(w - 175, 253 + row, 21., INK, &format!("{value:.5e}"));
        }
    }
    if s.points.iter().any(|p| p.value.is_none()) {
        page.rect(w - 218, 708, 28, 20, color(None, s.limits));
        page.text(w - 175, 726, 21., INK, "Undefined phase");
    }
    page.rect(60, h - 73, w - 120, 2, LINE);
    page.text(
        60,
        h - 34,
        21.,
        MUTED,
        if view.spectral {
            "Cell center   /   dt exp(+i2 pi f t)   /   finite window   /   no extra normalization"
        } else {
            "Yee sampling   /   E at N    /    H and Z0H at N - 1/2    /    full slice"
        },
    );
    let description = format!("{} | {} | {} | {}", d.id, title, stamp, pos);
    encode_png([w, h], &page.rgb, Some(description))
}
