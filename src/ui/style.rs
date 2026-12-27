//! Cores, fontes e pequenos componentes. A única cor forte da tela é a dos motores.
use eframe::egui::*;
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0b, 0x0e, 0x14);
pub const SURFACE: Color32 = Color32::from_rgb(0x12, 0x16, 0x1f);
pub const RAISED: Color32 = Color32::from_rgb(0x1b, 0x21, 0x2e);
pub const LINE: Color32 = Color32::from_rgb(0x26, 0x2d, 0x3c);
pub const INK: Color32 = Color32::from_rgb(0xe9, 0xed, 0xf5);
pub const DIM: Color32 = Color32::from_rgb(0x97, 0xa2, 0xb8);
pub const BAD: Color32 = Color32::from_rgb(0xff, 0x7d, 0x7d);
/// Ordem fixa: motores vizinhos são distinguíveis também com daltonismo
/// (validadas contra SURFACE). A última é "já estava no disco".
pub const ENGINE: [Color32; crate::MOTORES + 1] = [
    Color32::from_rgb(0x3f, 0x8c, 0xff),
    Color32::from_rgb(0xe8, 0x62, 0x2c),
    Color32::from_rgb(0x12, 0xa5, 0x94),
    Color32::from_rgb(0xc6, 0x5b, 0xd6),
    Color32::from_rgb(0xc9, 0x85, 0x00),
    Color32::from_rgb(0x8b, 0x6c, 0xf5),
    Color32::from_rgb(0x5a, 0x9e, 0x1f),
    Color32::from_rgb(0x0f, 0x9f, 0xc4),
    Color32::from_rgb(0x74, 0x7f, 0x94),
];

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}
pub fn alpha(c: Color32, a: f32) -> Color32 {
    c.gamma_multiply(a)
}

pub fn display(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("display".into()))
}
pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}
pub fn body(size: f32) -> FontId {
    FontId::proportional(size)
}

pub fn install(ctx: &Context) {
    let mut f = FontDefinitions::default();
    let base = f.families[&FontFamily::Proportional].clone();
    let dir = std::env::var_os("WINDIR").map(|d| std::path::PathBuf::from(d).join("Fonts")).unwrap_or_default();
    // Fontes do próprio Windows; sem elas, usamos as que já vêm no egui.
    for (family, file) in [
        (FontFamily::Name("display".into()), "bahnschrift.ttf"),
        (FontFamily::Name("strong".into()), "seguisb.ttf"),
        (FontFamily::Proportional, "segoeui.ttf"),
    ] {
        let mut list = base.clone();
        if let Ok(b) = std::fs::read(dir.join(file)) {
            f.font_data.insert(file.into(), Arc::new(FontData::from_owned(b)));
            list.insert(0, file.into());
        }
        f.families.insert(family, list);
    }
    ctx.set_fonts(f);
    ctx.set_theme(Theme::Dark);
    ctx.global_style_mut(|s| {
        s.text_styles.insert(TextStyle::Body, body(14.0));
        s.text_styles.insert(TextStyle::Button, body(14.0));
        s.text_styles.insert(TextStyle::Small, body(12.0));
        s.text_styles.insert(TextStyle::Heading, display(22.0));
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(14.0, 7.0);
        s.spacing.interact_size.y = 30.0;
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.window_corner_radius = CornerRadius::same(14);
        v.extreme_bg_color = BG;
        v.override_text_color = Some(INK);
        v.selection.bg_fill = mix(SURFACE, ENGINE[0], 0.5);
        v.selection.stroke = Stroke::new(1.5, INK);
        for (w, fill, line) in [
            (&mut v.widgets.noninteractive, SURFACE, LINE),
            (&mut v.widgets.inactive, RAISED, LINE),
            (&mut v.widgets.hovered, mix(RAISED, INK, 0.09), mix(LINE, INK, 0.25)),
            (&mut v.widgets.active, mix(RAISED, INK, 0.16), INK),
            (&mut v.widgets.open, RAISED, LINE),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::new(1.0, line);
            w.fg_stroke = Stroke::new(1.5, INK);
            w.corner_radius = CornerRadius::same(8);
            w.expansion = 0.0;
        }
    });
}

pub fn text(t: impl Into<String>, font: FontId, color: Color32) -> RichText {
    RichText::new(t).font(font).color(color)
}

pub fn primary(ui: &mut Ui, label: &str) -> Response {
    ui.add(Button::new(text(label, strong(14.0), BG)).fill(INK).stroke(Stroke::NONE))
}

/// Uma linha de texto cortada com reticências na largura dada.
pub fn elide(ui: &Ui, s: &str, font: FontId, color: Color32, width: f32) -> Arc<Galley> {
    let mut job = text::LayoutJob::simple_singleline(s.into(), font, color);
    job.wrap = text::TextWrapping::truncate_at_width(width);
    ui.painter().layout_job(job)
}

/// O símbolo: quatro blocos que se encontram.
pub fn logo(p: &Painter, r: Rect) {
    let (c, gap) = (r.center(), r.width() * 0.05);
    let h = r.width() / 2.0 - gap;
    let (big, small) = ((h * 0.55) as u8, (h * 0.12) as u8);
    for (i, d) in [vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)].into_iter().enumerate() {
        let q = Rect::from_center_size(c + d * (gap + h / 2.0), Vec2::splat(h));
        // Só o canto de fora é arredondado: por dentro as peças se encaixam.
        let k = |n| if n == i { big } else { small };
        p.rect_filled(q, CornerRadius { nw: k(0), ne: k(1), se: k(2), sw: k(3) }, ENGINE[i]);
    }
}

pub fn window_icon() -> IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../assets/quadra.png")).expect("o ícone embutido é um PNG válido")
}

/// Número no formato brasileiro com uma casa decimal quando fizer diferença.
pub fn bytes(n: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB"];
    let (mut v, mut u) = (n as f64, 0);
    while v >= 1000.0 && u < 4 {
        v /= 1024.0;
        u += 1;
    }
    let s = if u == 0 || v >= 100.0 { format!("{v:.0}") } else { format!("{v:.1}") };
    format!("{} {}", s.replace('.', ","), units[u])
}
pub fn rate(n: u64) -> String {
    format!("{}/s", bytes(n))
}
pub fn percent(f: f32) -> String {
    // Nunca mostra 100% antes de terminar de verdade.
    let v = if f >= 1.0 { 100.0 } else { (f * 1000.0).floor() / 10.0 };
    if v >= 100.0 { "100%".into() } else { format!("{v:.1}%").replace('.', ",") }
}
pub fn eta(left: u64, rate: u64) -> String {
    if rate < 1024 {
        return "tempo indefinido".into();
    }
    let s = left / rate;
    match s {
        0..60 => format!("{} s restantes", s.max(1)),
        60..3600 => format!("{} min restantes", s.div_ceil(60)),
        3600..86400 => format!("{} h {} min restantes", s / 3600, s % 3600 / 60),
        _ => format!("{} dias restantes", s / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeros_em_portugues() {
        assert_eq!((bytes(0).as_str(), bytes(1536).as_str(), bytes(794820608).as_str()), ("0 B", "1,5 KiB", "758 MiB"));
        assert_eq!((percent(0.9999).as_str(), percent(1.0).as_str()), ("99,9%", "100%"));
        assert_eq!(eta(100, 0), "tempo indefinido");
    }
}
