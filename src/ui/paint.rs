//! Os três desenhos da tela: a fusão dos motores, o mosaico de peças e a velocidade.
use super::style::*;
use crate::MOTORES;
use crate::torrent::{Cell, DO_DISCO, slot};
use eframe::egui::*;
use std::collections::VecDeque;
use std::time::Instant;

pub struct Lane {
    pub port: u16,
    pub rate: u64,
    pub peers: usize,
    pub task: String,
    /// Progresso da parte que coube a este motor.
    pub part: f32,
    pub rejected: u64,
}

pub struct Core<'a> {
    pub progress: f32,
    /// Fração do arquivo trazida por cada motor; a última é o que já estava no disco.
    pub shares: [f32; MOTORES + 1],
    pub caption: &'a str,
    pub detail: &'a str,
}

fn bezier(a: Pos2, b: Pos2, t: f32) -> Pos2 {
    let m = (b.x - a.x) * 0.55;
    let (c, d, u) = (a + vec2(m, 0.0), b - vec2(m, 0.0), 1.0 - t);
    let k = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
    pos2(a.x * k[0] + c.x * k[1] + d.x * k[2] + b.x * k[3], a.y * k[0] + c.y * k[1] + d.y * k[2] + b.y * k[3])
}

/// Uma corrente por motor ligado, entrando no arquivo principal.
pub fn fusion(ui: &mut Ui, lanes: &[Lane], core: &Core, height: f32) {
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let p = ui.painter_at(r.expand(4.0));
    let now = ui.input(|i| i.time) as f32;
    let radius = height * 0.42;
    let center = pos2(r.right() - radius - 24.0, r.center().y);
    let row = height / lanes.len().max(1) as f32;
    // Com muitos motores, cada um ocupa uma linha só.
    let slim = row < 46.0;
    let label_w = (r.width() * 0.36).clamp(290.0, 380.0);

    for (e, l) in lanes.iter().enumerate() {
        let color = ENGINE[e];
        let top = r.top() + row * e as f32;
        let mid = top + row / 2.0;
        let bar = Rect::from_min_max(pos2(r.left(), top + row * 0.15), pos2(r.left() + 4.0, top + row * 0.85));
        p.rect_filled(bar, 2.0, color);
        let x = r.left() + 18.0;
        let right = r.left() + label_w;
        let info = format!("porta {}, {} {}", l.port, l.peers, if l.peers == 1 { "peer" } else { "peers" });
        let name = format!("Motor {}", e + 1);
        if slim {
            p.text(pos2(x, mid), Align2::LEFT_CENTER, name, strong(14.0), INK);
            p.text(pos2(x + 68.0, mid), Align2::LEFT_CENTER, info, body(12.0), DIM);
            p.text(pos2(right, mid), Align2::RIGHT_CENTER, rate(l.rate), display(15.0), INK);
        } else {
            p.text(pos2(x, mid - 10.0), Align2::LEFT_CENTER, name, strong(15.0), INK);
            p.text(pos2(x, mid + 10.0), Align2::LEFT_CENTER, info, body(12.5), DIM);
            p.text(pos2(right, mid - 10.0), Align2::RIGHT_CENTER, rate(l.rate), display(18.0), INK);
            let task = if l.rejected > 0 { format!("{}, {} recusadas", l.task, l.rejected) } else { l.task.clone() };
            p.text(pos2(right, mid + 10.0), Align2::RIGHT_CENTER, task, body(12.5), DIM);
        }

        let a = pos2(right + 18.0, mid);
        let b = pos2(center.x - radius + 2.0, center.y + (e as f32 - (lanes.len() as f32 - 1.0) / 2.0) * radius * 1.2 / lanes.len() as f32);
        let line: Vec<Pos2> = (0..=48).map(|i| bezier(a, b, i as f32 / 48.0)).collect();
        // A trilha acende até onde a parte deste motor já foi concluída.
        let lit = (l.part.clamp(0.0, 1.0) * 48.0) as usize;
        p.line(line.clone(), Stroke::new(2.0, mix(SURFACE, color, 0.22)));
        if lit > 0 {
            p.line(line[..=lit].to_vec(), Stroke::new(2.0, mix(SURFACE, color, 0.6)));
        }
        if l.rate > 2048 {
            let count = ((l.rate as f32 / 16384.0).log2().max(1.0) * 1.7) as usize + 2;
            for k in 0..count {
                let t = (now * 0.34 + k as f32 / count as f32 + e as f32 * 0.13).fract();
                let fade = (t * 8.0).min((1.0 - t) * 10.0).min(1.0);
                let q = bezier(a, b, t);
                p.circle_filled(q, 7.0, alpha(color, 0.16 * fade));
                p.circle_filled(q, 3.0, alpha(mix(color, Color32::WHITE, 0.35), fade));
            }
        }
    }

    // Anel: quanto do arquivo existe e quem trouxe cada parte.
    let arc = |from: f32, to: f32, w: f32, c: Color32| {
        let n = (((to - from) * 160.0).ceil() as usize).max(2);
        let pts = (0..=n)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / n as f32) * std::f32::consts::TAU - std::f32::consts::FRAC_PI_2;
                center + vec2(a.cos(), a.sin()) * (radius - 7.0)
            })
            .collect();
        p.line(pts, Stroke::new(w, c));
    };
    p.circle_filled(center, radius - 1.0, SURFACE);
    arc(0.0, 1.0, 12.0, RAISED);
    let mut at = 0.0;
    for (e, s) in core.shares.iter().enumerate().filter(|(_, s)| **s > 0.0) {
        let gap = if *s > 0.012 && *s < 0.999 { 0.004 } else { 0.0 };
        arc(at, at + s - gap, 12.0, ENGINE[e]);
        at += s;
    }
    p.text(center - vec2(0.0, 12.0), Align2::CENTER_CENTER, percent(core.progress), display(radius * 0.36), INK);
    p.text(center + vec2(0.0, 14.0), Align2::CENTER_CENTER, core.caption, strong(13.0), INK);
    p.text(center + vec2(0.0, 32.0), Align2::CENTER_CENTER, core.detail, body(12.0), DIM);
}

fn cell_color(c: Cell, time: f32) -> Color32 {
    match c {
        Cell::Missing => RAISED,
        Cell::Skipped => mix(BG, SURFACE, 0.6),
        // A divisão do trabalho fica visível antes mesmo de baixar.
        Cell::Waiting(e) => mix(SURFACE, ENGINE[e.min(MOTORES - 1)], 0.2),
        Cell::Active(e, f) => mix(SURFACE, ENGINE[e.min(MOTORES - 1)], 0.36 + 0.24 * f + 0.06 * (time * 5.0).sin()),
        Cell::Staged => INK,
        Cell::Done(o) => ENGINE[slot(o)],
    }
}

/// O arquivo principal, peça por peça, na cor do motor que a trouxe.
pub fn mosaic(ui: &mut Ui, cells: &[Cell], recent: &VecDeque<(u32, Instant)>, height: f32) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    if cells.is_empty() {
        ui.painter().rect_filled(r, 6.0, SURFACE);
        ui.painter().text(r.center(), Align2::CENTER_CENTER, "O mapa aparece assim que os metadados chegarem", body(13.0), DIM);
        return;
    }
    // O maior quadrado que faz tudo caber; se não couber, agrupa peças vizinhas.
    let fit = |s: f32| ((r.width() / s) as usize, (height / s) as usize);
    let step = (7..=26).rev().map(|s| s as f32).find(|s| fit(*s).0 * fit(*s).1 >= cells.len()).unwrap_or(7.0);
    let (cols, rows) = fit(step);
    let slots = (cols * rows).min(cells.len()).max(1);
    let range = |i: usize| i * cells.len() / slots..(i + 1) * cells.len() / slots;
    let time = ui.input(|i| i.time) as f32;
    let p = ui.painter();
    let place = |i: usize| Rect::from_min_size(r.min + vec2((i % cols) as f32, (i / cols) as f32) * step, Vec2::splat(step - 2.0));
    for i in 0..slots {
        let g = range(i);
        let n = g.len() as f32;
        let mut s = [0.0; 3];
        for c in &cells[g] {
            let c = cell_color(*c, time);
            s[0] += c.r() as f32;
            s[1] += c.g() as f32;
            s[2] += c.b() as f32;
        }
        p.rect_filled(place(i), 2.0, Color32::from_rgb((s[0] / n) as u8, (s[1] / n) as u8, (s[2] / n) as u8));
    }
    for (piece, at) in recent {
        let age = at.elapsed().as_secs_f32() / 0.9;
        if age < 1.0 && (*piece as usize) < cells.len() {
            let i = ((*piece as usize + 1) * slots).div_ceil(cells.len()).saturating_sub(1).min(slots - 1);
            p.rect_filled(place(i), 2.0, alpha(Color32::WHITE, (1.0 - age) * 0.85));
        }
    }
    if let Some(m) = resp.hover_pos() {
        let c = ((m - r.min) / step).floor();
        let i = c.y as usize * cols + c.x as usize;
        if (c.x as usize) < cols && i < slots {
            p.rect_stroke(place(i), 2.0, Stroke::new(1.5, INK), StrokeKind::Outside);
            let g = range(i);
            let what = match cells[g.start] {
                _ if g.len() > 1 => {
                    let ok = cells[g.clone()].iter().filter(|c| matches!(c, Cell::Done(_))).count();
                    format!("{ok} de {} validadas", g.len())
                }
                Cell::Missing => "falta".into(),
                Cell::Waiting(e) => format!("na fila do motor {}", e + 1),
                Cell::Skipped => "arquivo não selecionado".into(),
                Cell::Active(e, f) => format!("motor {} baixando, {}", e + 1, percent(f.min(0.999))),
                Cell::Staged => "sendo validada".into(),
                Cell::Done(DO_DISCO) => "validada, já estava no disco".into(),
                Cell::Done(o) => format!("validada, trazida pelo motor {o}"),
            };
            let name = if g.len() > 1 { format!("Peças {} a {}", g.start, g.end - 1) } else { format!("Peça {}", g.start) };
            resp.on_hover_text_at_pointer(format!("{name}: {what}"));
        }
    }
}

/// Velocidade empilhada dos quatro motores nos últimos dois minutos.
pub fn speed(ui: &mut Ui, hist: &VecDeque<[u32; MOTORES]>, span: usize) {
    let size = vec2(ui.available_width(), ui.available_height().max(120.0));
    let (full, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter_at(full);
    let r = Rect::from_min_max(full.min + vec2(72.0, 8.0), full.max - vec2(6.0, 24.0));
    let peak = hist.iter().map(|h| h.iter().map(|v| *v as u64).sum::<u64>()).max().unwrap_or(0).max(100 * 1024) as f32;
    // Teto redondo: 1, 2 ou 5 vezes uma potência de dois da unidade.
    let mut unit = 1024.0f32;
    while unit * 1024.0 <= peak {
        unit *= 1024.0;
    }
    let top = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1024.0].iter().map(|k| k * unit).find(|t| *t >= peak).unwrap_or(peak);
    for k in 0..=2 {
        let y = r.bottom() - r.height() * k as f32 / 2.0;
        p.hline(r.x_range(), y, Stroke::new(1.0, if k == 0 { LINE } else { mix(BG, LINE, 0.6) }));
        p.text(pos2(r.left() - 10.0, y), Align2::RIGHT_CENTER, rate((top * k as f32 / 2.0) as u64), body(11.5), DIM);
    }
    p.text(pos2(r.left(), full.bottom()), Align2::LEFT_BOTTOM, "há 2 min", body(11.5), DIM);
    p.text(pos2(r.right(), full.bottom()), Align2::RIGHT_BOTTOM, "agora", body(11.5), DIM);
    if hist.len() < 2 {
        p.text(r.center(), Align2::CENTER_CENTER, "A velocidade aparece aqui quando o download começar", body(13.0), DIM);
        return;
    }
    let dx = r.width() / (span - 1) as f32;
    let x = |i: usize| r.right() - (hist.len() - 1 - i) as f32 * dx;
    let y = |v: f32| r.bottom() - v / top * r.height();
    let mut base = vec![0.0f32; hist.len()];
    for e in 0..MOTORES {
        let above: Vec<f32> = hist.iter().zip(&base).map(|(h, b)| b + h[e] as f32).collect();
        if hist.iter().any(|h| h[e] > 0) {
            let mut m = Mesh::default();
            for i in 0..hist.len() {
                m.colored_vertex(pos2(x(i), y(above[i])), ENGINE[e]);
                m.colored_vertex(pos2(x(i), y(base[i])), ENGINE[e]);
                if i > 0 {
                    let k = i as u32 * 2;
                    m.add_triangle(k - 2, k - 1, k);
                    m.add_triangle(k - 1, k, k + 1);
                }
            }
            p.add(m);
            p.line((0..hist.len()).map(|i| pos2(x(i), y(above[i]))).collect(), Stroke::new(2.0, BG));
        }
        base = above;
    }
    if let Some(m) = resp.hover_pos().filter(|m| r.contains(*m)) {
        let back = ((r.right() - m.x) / dx).round() as usize;
        if back < hist.len() {
            let i = hist.len() - 1 - back;
            p.vline(x(i), r.y_range(), Stroke::new(1.0, DIM));
            let h = hist[i];
            resp.on_hover_ui_at_pointer(|ui| {
                let total: u64 = h.iter().map(|v| *v as u64).sum();
                ui.label(text(format!("{} há {back} s", rate(total)), strong(13.0), INK));
                for (e, v) in h.iter().enumerate() {
                    ui.horizontal(|ui| {
                        let (d, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                        ui.painter().rect_filled(d, 2.0, ENGINE[e]);
                        ui.label(format!("Motor {}: {}", e + 1, rate(*v as u64)));
                    });
                }
            });
        }
    }
}
