use eframe::egui::*;
use std::{fs, path::PathBuf};
pub const INK: Color32 = Color32::from_rgb(19, 42, 74);
pub const BLUE: Color32 = Color32::from_rgb(24, 83, 200);
pub const FADE: Color32 = Color32::from_rgb(80, 103, 139);
pub const BG: Color32 = Color32::from_rgb(244, 248, 253);
pub const LINE: Color32 = Color32::from_rgb(210, 222, 239);
pub const PALE: Color32 = Color32::from_rgb(229, 239, 255);
pub const OK: Color32 = Color32::from_rgb(19, 117, 102);
pub const BAD: Color32 = Color32::from_rgb(172, 57, 31);
pub const AMBER: Color32 = Color32::from_rgb(144, 78, 9);
pub const WHITE: Color32 = Color32::WHITE;

pub fn init(ctx: &Context) {
    let folder = if cfg!(windows) {
        PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| r"C:\Windows".into()))
            .join("Fonts")
    } else {
        PathBuf::from("/System/Library/Fonts")
    };
    let mut fonts = FontDefinitions::default();
    for (name, idx) in [
        ("msyh.ttc", 1),
        ("msyh.ttc", 0),
        ("simhei.ttf", 0),
        ("simsun.ttc", 0),
        ("PingFang.ttc", 0),
        ("STHeiti Medium.ttc", 0),
        ("Supplemental/Songti.ttc", 0),
    ] {
        use ab_glyph::{Font, FontRef};
        let Ok(b) = fs::read(folder.join(name)) else {
            continue;
        };
        let Ok(font) = FontRef::try_from_slice_and_index(&b, idx) else {
            continue;
        };
        if !"空心微管建模".chars().all(|c| font.glyph_id(c).0 != 0) {
            continue;
        }
        let mut f = FontData::from_owned(b);
        f.index = idx;
        fonts.font_data.insert("中文".into(), f.into());
        for fam in [FontFamily::Proportional, FontFamily::Monospace] {
            fonts.families.entry(fam).or_default().push("中文".into());
        }
        let mut heading = fonts.families[&FontFamily::Proportional].clone();
        if let Ok(bold) = fs::read(folder.join("msyhbd.ttc")) {
            let mut bold = FontData::from_owned(bold);
            bold.index = idx;
            fonts.font_data.insert("标题".into(), bold.into());
            heading.insert(0, "标题".into());
        }
        fonts
            .families
            .insert(FontFamily::Name("标题".into()), heading);
        break;
    }
    // A missing CJK face must not leave egui without its named heading family.
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    fonts
        .families
        .entry(FontFamily::Name("标题".into()))
        .or_insert(fallback);
    ctx.set_fonts(fonts);
    ctx.set_theme(Theme::Light);
    ctx.set_visuals(Visuals::light());
    ctx.style_mut(|s| {
        for (k, h) in [
            (TextStyle::Body, 15.),
            (TextStyle::Button, 15.),
            (TextStyle::Small, 13.),
            (TextStyle::Heading, 21.),
        ] {
            s.text_styles.insert(k, FontId::proportional(h));
        }
        s.spacing.item_spacing = vec2(8., 7.);
        s.spacing.button_padding = vec2(10., 6.);
        s.spacing.interact_size.y = 29.;
        s.spacing.menu_margin = Margin::same(7);
        s.spacing.menu_spacing = 4.;
        let v = &mut s.visuals;
        v.panel_fill = WHITE;
        v.window_fill = WHITE;
        v.faint_bg_color = BG;
        v.extreme_bg_color = BG;
        v.hyperlink_color = BLUE;
        v.selection.bg_fill = PALE;
        v.selection.stroke = Stroke::new(1.5_f32, BLUE);
        v.widgets.noninteractive.bg_stroke = Stroke::new(1_f32, LINE);
        v.widgets.noninteractive.fg_stroke = Stroke::new(1_f32, INK);
        v.widgets.inactive.fg_stroke = Stroke::new(1_f32, INK);
        v.widgets.inactive.weak_bg_fill = WHITE;
        v.widgets.inactive.bg_fill = LINE;
        v.widgets.inactive.bg_stroke = Stroke::new(1_f32, LINE);
        for w in [&mut v.widgets.hovered, &mut v.widgets.active] {
            w.weak_bg_fill = PALE;
            w.bg_fill = PALE;
            w.fg_stroke = Stroke::new(1.5_f32, BLUE);
            w.bg_stroke = Stroke::new(1_f32, BLUE);
            w.expansion = 0.;
        }
        v.widgets.open.weak_bg_fill = PALE;
        v.widgets.open.fg_stroke = Stroke::new(1_f32, BLUE);
    });
}
pub fn note(t: impl Into<String>) -> RichText {
    RichText::new(t).color(FADE).size(13.)
}
pub fn h(t: impl Into<String>, n: f32) -> RichText {
    RichText::new(t)
        .font(FontId::new(n, FontFamily::Name("标题".into())))
        .color(INK)
}
pub fn primary(t: impl Into<String>) -> Button<'static> {
    Button::new(RichText::new(t).strong().color(WHITE))
        .fill(BLUE)
        .stroke(Stroke::NONE)
        .corner_radius(7.)
        .min_size(vec2(0., 34.))
}
pub fn card() -> Frame {
    Frame::new()
        .inner_margin(16)
        .fill(WHITE)
        .stroke(Stroke::new(1_f32, LINE))
        .corner_radius(12.)
}
pub fn line() -> Frame {
    Frame::new()
        .inner_margin(Margin::symmetric(16, 6))
        .fill(WHITE)
        .stroke(Stroke::new(1_f32, LINE))
}
pub fn brand(ui: &mut Ui) {
    let (r, _) = ui.allocate_exact_size(vec2(32., 32.), Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, 8., BLUE);
    for (y, c) in [(-3., WHITE), (3., Color32::from_rgb(117, 242, 221))] {
        p.add(Shape::line(
            (0..=32)
                .map(|i| {
                    let t = i as f32 / 32.;
                    r.center() + vec2((t - 0.5) * 25., y - 5. * (std::f32::consts::TAU * t).sin())
                })
                .collect(),
            Stroke::new(2_f32, c),
        ));
    }
    ui.label(h("TubeFDTD", 21.));
}
pub fn row(ui: &mut Ui, t: &str, sel: bool) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(ui.available_width(), 32.), Sense::click());
    let p = ui.painter();
    p.rect_filled(
        rect,
        6.,
        if sel {
            PALE
        } else if r.hovered() {
            BG
        } else {
            WHITE
        },
    );
    if sel {
        p.rect_stroke(
            rect,
            6.,
            Stroke::new(1_f32, Color32::from_rgb(167, 198, 255)),
            StrokeKind::Inside,
        );
    }
    let color = if sel { BLUE } else { INK };
    let x = rect.min.x + 12.;
    let mut job = eframe::egui::text::LayoutJob::simple_singleline(
        t.into(),
        FontId::proportional(15.),
        color,
    );
    job.wrap = eframe::egui::text::TextWrapping::truncate_at_width((rect.width() - 19.).max(4.));
    let galley = p.layout_job(job);
    p.galley(
        pos2(x, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    if sel || r.hovered() {
        let mut b = r.rect.shrink2(vec2(0., 4.));
        b.max.x = b.min.x + 3.;
        ui.painter()
            .rect_filled(b, 3., if sel { BLUE } else { LINE });
    }
    r = r.on_hover_text(t);
    r
}
pub fn centered(ui: &mut Ui, width: f32, inside: impl FnOnce(&mut Ui)) {
    let w = ui.available_width().min(width);
    let mut rect = ui.available_rect_before_wrap();
    rect.min.x += (rect.width() - w) * 0.5;
    rect.max.x = rect.min.x + w;
    ui.scope_builder(
        UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
        |ui| {
            ui.set_width(w);
            inside(ui);
        },
    );
}
