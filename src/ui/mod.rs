//! Interface.
mod paint;
pub mod style;

use crate::MOTORES;
use crate::create::{self, Progress};
use crate::meta::{Hash, Source};
use crate::session::Session;
use crate::swarm::Mode;
use crate::torrent::{Cell, DO_DISCO, HISTORY, Kind, Settings, Status, Torrent, piece_view, slot};
use eframe::egui::*;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant, SystemTime};
use style::*;

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Speed,
    Files,
    Peers,
    Trackers,
    Log,
}

enum Dialog {
    Add { link: String, source: Option<Source>, dir: PathBuf, error: Option<String> },
    Remove { hash: Hash, name: String, delete: bool, seed_only: bool },
    Settings(Settings),
    Share(Sharing),
}

/// Leitura, em outra thread, do que vai ser compartilhado.
struct Sharing {
    name: String,
    progress: Arc<Progress>,
    result: Receiver<anyhow::Result<(Source, PathBuf)>>,
    error: Option<String>,
}
impl Drop for Sharing {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Relaxed);
    }
}

pub struct App {
    session: Session,
    selected: Option<Hash>,
    tab: Tab,
    dialog: Option<Dialog>,
    toast: Option<(String, Instant)>,
    saved: Instant,
}

/// Resumo de um torrent para a lista lateral.
struct Card {
    hash: Hash,
    name: String,
    status: Status,
    progress: f32,
    shares: [f32; MOTORES + 1],
    down: u64,
    up: u64,
    total: u64,
    left: u64,
}

fn card(t: &Torrent) -> Card {
    let i = t.inner.lock().unwrap();
    let mut by = [0u64; MOTORES + 1];
    let (mut wanted, mut have) = (0u64, 0u64);
    if let Some(m) = &i.meta {
        let w = Torrent::wanted_pieces(m, &i.files);
        for (p, o) in i.owner.iter().enumerate() {
            let n = m.piece_size(p as u32) as u64;
            if w[p] {
                wanted += n;
            }
            if *o != 0 && w[p] {
                have += n;
                by[slot(*o)] += n;
            }
        }
    }
    let mut progress = if wanted > 0 { have as f32 / wanted as f32 } else { 0.0 };
    let mut shares = by.map(|b| if wanted > 0 { b as f32 / wanted as f32 } else { 0.0 });
    if i.status == Status::Checking {
        progress = t.checked.load(Relaxed) as f32 / i.owner.len().max(1) as f32;
        shares = [0.0; MOTORES + 1];
        shares[MOTORES] = progress;
    }
    Card {
        hash: t.hash,
        name: i.name.clone(),
        progress,
        shares,
        down: t.engines.iter().map(|e| e.rate_down.load(Relaxed)).sum(),
        up: t.engines.iter().map(|e| e.rate_up.load(Relaxed)).sum(),
        total: wanted,
        left: wanted - have,
        status: i.status.clone(),
    }
}

fn status_text(c: &Card) -> String {
    match &c.status {
        Status::Paused => "Pausado".into(),
        Status::Metadata => "Buscando metadados".into(),
        Status::Checking => format!("Validando o disco, {}", percent(c.progress)),
        Status::Downloading if c.down < 1024 => "Procurando peers".into(),
        Status::Downloading => format!("{}, {}", rate(c.down), eta(c.left, c.down)),
        Status::Seeding if c.up >= 1024 => format!("Compartilhando a {}", rate(c.up)),
        Status::Seeding => "Completo, compartilhando".into(),
        Status::Error(e) => format!("Erro: {e}"),
    }
}

impl App {
    pub fn new(session: Session) -> Self {
        let selected = session.torrents().first().map(|t| t.hash);
        Self { session, selected, tab: Tab::Speed, dialog: None, toast: None, saved: Instant::now() }
    }
    pub fn session(&self) -> &Session {
        &self.session
    }

    fn say(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), Instant::now()));
    }

    /// Lê o arquivo ou pasta e, ao terminar, compartilha e copia o link magnet.
    pub fn share(&mut self, path: &Path) {
        let progress = Arc::new(Progress::default());
        let (tx, result) = channel();
        let trackers = self.session.shared.settings.read().unwrap().trackers.clone();
        let (p, from) = (progress.clone(), path.to_path_buf());
        std::thread::spawn(move || tx.send(create::from_path(&from, trackers, &p)));
        let name = path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned();
        self.dialog = Some(Dialog::Share(Sharing { name, progress, result, error: None }));
    }

    /// Um .torrent ou magnet abre a janela de adicionar; outro arquivo ou pasta é compartilhado.
    pub fn open_input(&mut self, input: &str) {
        let path = Path::new(input);
        if path.is_dir() || path.is_file() && !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("torrent")) {
            return self.share(path);
        }
        let dir = self.session.shared.settings.read().unwrap().dir.clone();
        let magnet = input.trim().starts_with("magnet:");
        let read = if magnet {
            Source::from_magnet(input)
        } else {
            std::fs::read(input).map_err(Into::into).and_then(|b| Source::from_torrent(&b))
        };
        let link = if magnet { input.trim().to_string() } else { String::new() };
        self.dialog = Some(match read {
            Ok(s) => Dialog::Add { link, source: Some(s), dir, error: None },
            Err(e) => Dialog::Add { link, source: None, dir, error: Some(format!("Não foi possível abrir: {e:#}")) },
        });
    }

    fn open_add(&mut self) {
        let dir = self.session.shared.settings.read().unwrap().dir.clone();
        self.dialog = Some(Dialog::Add { link: String::new(), source: None, dir, error: None });
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        let torrents = self.session.torrents();
        if !torrents.iter().any(|t| Some(t.hash) == self.selected) {
            self.selected = torrents.first().map(|t| t.hash);
        }
        // Soltar um arquivo ou colar um magnet funciona em qualquer lugar da janela.
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(p) = dropped.filter(|_| !matches!(self.dialog, Some(Dialog::Share(_)))) {
            self.open_input(&p.to_string_lossy());
        }
        if self.dialog.is_none() {
            let pasted = ctx.input(|i| i.events.iter().find_map(|e| if let Event::Paste(s) = e { Some(s.clone()) } else { None }));
            if let Some(s) = pasted.filter(|s| s.trim().starts_with("magnet:")) {
                self.open_input(&s);
            }
        }

        let cards: Vec<Card> = torrents.iter().map(|t| card(t)).collect();
        Panel::left("lista")
            .exact_size(304.0)
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(SURFACE).inner_margin(Margin::same(16)))
            .show(ui, |ui| self.sidebar(ui, &cards));
        CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(28, 22))).show(ui, |ui| {
            let now = torrents.iter().zip(&cards).find(|(t, _)| Some(t.hash) == self.selected);
            match now {
                Some((t, c)) => self.detail(ui, t, c),
                None => self.empty(ui),
            }
        });
        self.dialogs(&ctx);
        self.draw_toast(&ctx);
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let p = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("soltar")));
            let r = ctx.content_rect();
            p.rect_filled(r, 0.0, alpha(BG, 0.85));
            p.text(r.center(), Align2::CENTER_CENTER, "Solte para compartilhar", display(34.0), INK);
        }

        if self.saved.elapsed() > Duration::from_secs(5) {
            self.saved = Instant::now();
            if let Err(e) = self.session.save_if_dirty() {
                self.say(format!("Não foi possível salvar a sessão: {e:#}"));
            }
        }
        let busy = cards.iter().any(|c| c.down > 0 || c.status == Status::Checking);
        ctx.request_repaint_after(Duration::from_millis(if busy { 33 } else { 500 }));
    }

    fn sidebar(&mut self, ui: &mut Ui, cards: &[Card]) {
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(30.0, 30.0), Sense::hover());
            logo(ui.painter(), r);
            ui.label(text("Quadra", display(26.0), INK));
        });
        ui.add_space(10.0);
        let add = Button::new(text("Adicionar torrent", strong(14.0), BG)).fill(INK).stroke(Stroke::NONE);
        if ui.add_sized([ui.available_width(), 38.0], add).clicked() {
            self.open_add();
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(text("Compartilhar", strong(13.0), DIM));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Pasta").on_hover_text("Escolha uma pasta e receba o link magnet").clicked()
                    && let Some(p) = rfd::FileDialog::new().pick_folder()
                {
                    self.share(&p);
                }
                if ui.button("Arquivo").on_hover_text("Escolha um arquivo e receba o link magnet").clicked()
                    && let Some(p) = rfd::FileDialog::new().pick_file()
                {
                    self.share(&p);
                }
            });
        });
        ui.add_space(8.0);
        Panel::bottom("rodape").show_separator_line(false).frame(Frame::new().inner_margin(Margin { top: 10, ..Margin::ZERO })).show(ui, |ui| {
            let (d, u) = cards.iter().fold((0, 0), |s, c| (s.0 + c.down, s.1 + c.up));
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(text(format!("Recebendo {}", rate(d)), body(12.5), DIM));
                    ui.label(text(format!("Enviando {}", rate(u)), body(12.5), DIM));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Opções").clicked() {
                        self.dialog = Some(Dialog::Settings(self.session.shared.settings.read().unwrap().clone()));
                    }
                });
            });
        });
        ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            for c in cards {
                let on = self.selected == Some(c.hash);
                let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 74.0), Sense::click());
                resp.widget_info(|| WidgetInfo::selected(Role::Button, true, on, &c.name));
                let p = ui.painter_at(r);
                if on || resp.hovered() || resp.has_focus() {
                    p.rect_filled(r, 10.0, if on { RAISED } else { mix(SURFACE, RAISED, 0.55) });
                }
                let w = r.width() - 24.0;
                let o = r.min + vec2(12.0, 10.0);
                let bad = matches!(c.status, Status::Error(_));
                p.galley(o, elide(ui, &c.name, strong(14.0), INK, w), INK);
                p.galley(o + vec2(0.0, 21.0), elide(ui, &status_text(c), body(12.0), if bad { BAD } else { DIM }, w), DIM);
                let bar = Rect::from_min_size(o + vec2(0.0, 46.0), vec2(w, 5.0));
                p.rect_filled(bar, 2.5, if on { BG } else { RAISED });
                let mut x = bar.left();
                for (e, s) in c.shares.iter().enumerate().filter(|(_, s)| **s > 0.0) {
                    let q = Rect::from_min_size(pos2(x, bar.top()), vec2((bar.width() * s).max(1.0), 5.0));
                    p.rect_filled(q, 2.0, ENGINE[e]);
                    x += bar.width() * s;
                }
                if resp.clicked() {
                    self.selected = Some(c.hash);
                }
            }
        });
    }

    fn empty(&mut self, ui: &mut Ui) {
        let h = ui.available_height();
        ui.vertical_centered(|ui| {
            ui.add_space((h * 0.5 - 170.0).max(0.0));
            let (r, _) = ui.allocate_exact_size(vec2(104.0, 104.0), Sense::hover());
            logo(ui.painter(), r);
            ui.add_space(20.0);
            ui.label(text("Vários motores, um arquivo", display(32.0), INK));
            ui.label(text("Solte um arquivo .torrent aqui ou cole um link magnet com Ctrl+V.", body(15.0), DIM));
            ui.label(text("Para compartilhar, solte qualquer outro arquivo ou pasta.", body(15.0), DIM));
            ui.add_space(14.0);
            if ui.button("Escolher arquivo .torrent").clicked() {
                self.pick_file();
            }
        });
    }

    fn pick_file(&mut self) {
        if let Some(f) = rfd::FileDialog::new().add_filter("Torrent", &["torrent"]).pick_file() {
            self.open_input(&f.to_string_lossy());
        }
    }

    fn detail(&mut self, ui: &mut Ui, t: &Arc<Torrent>, c: &Card) {
        ui.horizontal(|ui| {
            let w = ui.available_width();
            ui.vertical(|ui| {
                ui.set_width((w - 400.0).max(200.0));
                ui.spacing_mut().item_spacing.y = 4.0;
                let g = elide(ui, &c.name, display(25.0), INK, (w - 410.0).max(200.0));
                ui.label(g).on_hover_text(&c.name);
                let size = if c.total > 0 { format!("{}. ", bytes(c.total)) } else { String::new() };
                let color = if matches!(c.status, Status::Error(_)) { BAD } else { DIM };
                ui.label(text(format!("{size}{}", status_text(c)), body(13.5), color));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.button("Remover").clicked() {
                    self.dialog = Some(Dialog::Remove { hash: t.hash, name: c.name.clone(), delete: false, seed_only: t.inner.lock().unwrap().seed_only });
                }
                if ui.button("Abrir pasta").clicked() {
                    self.open_folder(t);
                }
                let ready = t.inner.lock().unwrap().meta.is_some() && c.status != Status::Checking;
                if ui.add_enabled(ready, Button::new("Revalidar")).on_hover_text("Confere de novo cada peça gravada no disco").clicked() {
                    t.recheck();
                }
                let idle = matches!(c.status, Status::Paused | Status::Error(_));
                if ui.button(if idle { "Continuar" } else { "Pausar" }).clicked() {
                    if idle { t.start() } else { t.stop() }
                }
            });
        });
        ui.add_space(14.0);

        let (cells, recent, history, run) = {
            let i = t.inner.lock().unwrap();
            (piece_view(&i), i.recent.clone(), i.history.clone(), i.run.clone())
        };
        let engines = t.active.load(Relaxed);
        let mut mine = [(0usize, 0usize); MOTORES];
        for (p, cell) in cells.iter().enumerate() {
            match cell {
                Cell::Done(o) if *o != DO_DISCO => {
                    let m = &mut mine[slot(*o)];
                    *m = (m.0 + 1, m.1 + 1);
                }
                Cell::Waiting(e) | Cell::Active(e, _) => mine[(*e).min(MOTORES - 1)].1 += 1,
                Cell::Staged => {
                    if let Some(r) = &run {
                        mine[(r.swarm.lock().unwrap().territory[p] as usize).min(MOTORES - 1)].1 += 1;
                    }
                }
                _ => {}
            }
        }
        let peers: Vec<_> = run.as_ref().map(|r| r.peers.lock().unwrap().clone()).unwrap_or_default();
        let lanes: [paint::Lane; MOTORES] = std::array::from_fn(|e| {
            let s = &t.engines[e];
            let down = s.rate_down.load(Relaxed);
            let (ok, all) = mine[e];
            paint::Lane {
                port: self.session.shared.port(e),
                rate: if c.status == Status::Seeding { s.rate_up.load(Relaxed) } else { down },
                peers: peers.iter().filter(|p| p.engine == e).count(),
                part: if all > 0 { ok as f32 / all as f32 } else { 0.0 },
                task: match c.status {
                    Status::Downloading if all > 0 => format!("{ok} de {all} peças"),
                    Status::Seeding => "compartilhando".into(),
                    Status::Paused | Status::Error(_) => "parado".into(),
                    Status::Checking => "validando".into(),
                    _ => "procurando peers".into(),
                },
                rejected: s.rejected.load(Relaxed),
            }
        });
        let ok = cells.iter().filter(|c| matches!(c, Cell::Done(_))).count();
        let detail = if cells.is_empty() { "sem metadados".to_string() } else { format!("{ok} de {} peças", cells.len()) };
        let caption = if c.status == Status::Checking { "Validando" } else { "Arquivo principal" };
        let core = paint::Core { progress: c.progress, shares: c.shares, caption, detail: &detail };
        paint::fusion(ui, &lanes[..engines], &core, (ui.available_height() * 0.36).clamp(210.0, 270.0));

        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(text("Mapa de peças", strong(14.0), INK));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let key = |ui: &mut Ui, name: &str, color: Color32| {
                    ui.label(text(name, body(12.0), DIM));
                    let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
                    ui.painter().rect_filled(r, 2.0, color);
                    ui.add_space(6.0);
                };
                key(ui, "Validando", INK);
                if cells.iter().any(|c| matches!(c, Cell::Done(DO_DISCO))) {
                    key(ui, "Já estava no disco", ENGINE[MOTORES]);
                }
                // Um motor já desligado continua na legenda se trouxe alguma peça.
                for e in (0..MOTORES).rev().filter(|e| *e < engines || mine[*e].0 > 0) {
                    key(ui, &format!("Motor {}", e + 1), ENGINE[e]);
                }
            });
        });
        paint::mosaic(ui, &cells, &recent, (ui.available_height() * 0.38).clamp(90.0, 170.0));

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 20.0;
            for (tab, name) in [
                (Tab::Speed, "Velocidade"),
                (Tab::Files, "Arquivos"),
                (Tab::Peers, "Peers"),
                (Tab::Trackers, "Trackers"),
                (Tab::Log, "Registro"),
            ] {
                let on = self.tab == tab;
                let r = ui.add(Button::new(text(name, strong(14.0), if on { INK } else { DIM })).frame(false));
                if on {
                    ui.painter().hline(r.rect.x_range(), r.rect.bottom(), Stroke::new(2.0, INK));
                }
                if r.clicked() {
                    self.tab = tab;
                }
            }
            if let Some(link) = t.magnet() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Copiar link magnet").clicked() {
                        ui.ctx().copy_text(link);
                        self.say("Link magnet copiado");
                    }
                });
            }
        });
        ui.add_space(4.0);
        ui.spacing_mut().interact_size.y = 22.0;
        ui.spacing_mut().item_spacing.y = 3.0;
        match self.tab {
            Tab::Speed => paint::speed(ui, &history, HISTORY),
            Tab::Files => self.files(ui, t),
            Tab::Peers => peers_table(ui, &peers, cells.len()),
            Tab::Trackers => trackers(ui, t),
            Tab::Log => log(ui, t),
        }
    }

    fn files(&mut self, ui: &mut Ui, t: &Arc<Torrent>) {
        let (meta, mut files, owner) = {
            let i = t.inner.lock().unwrap();
            (i.meta.clone(), i.files.clone(), i.owner.clone())
        };
        let Some(m) = meta else {
            ui.label(text("A lista aparece assim que os metadados chegarem.", body(13.0), DIM));
            return;
        };
        let mut changed = false;
        ScrollArea::vertical().auto_shrink(false).show_rows(ui, 26.0, m.files.len(), |ui, rows| {
            for n in rows {
                let f = &m.files[n];
                ui.horizontal(|ui| {
                    ui.set_height(26.0);
                    let name = f.path.strip_prefix(&m.name).ok().filter(|p| !p.as_os_str().is_empty()).unwrap_or(&f.path);
                    let g = elide(ui, &name.to_string_lossy(), body(13.5), INK, ui.available_width() - 230.0);
                    changed |= ui.checkbox(&mut files[n], g).changed();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let r = m.file_pieces(f);
                        let ok = owner[r.clone()].iter().filter(|o| **o != 0).count();
                        let done = if r.is_empty() { 1.0 } else { ok as f32 / r.len() as f32 };
                        ui.add_sized([60.0, 20.0], Label::new(text(percent(done), body(13.0), DIM)));
                        ui.label(text(bytes(f.len), body(13.0), DIM));
                    });
                });
            }
        });
        if changed {
            if files.iter().any(|f| *f) {
                t.set_files(files);
            } else {
                self.say("Deixe pelo menos um arquivo selecionado");
            }
        }
    }

    fn open_folder(&mut self, t: &Torrent) {
        let i = t.inner.lock().unwrap();
        let inside = i.dir.join(&i.name);
        let dir = if inside.is_dir() { inside } else { i.dir.clone() };
        drop(i);
        #[cfg(windows)]
        let cmd = "explorer";
        #[cfg(target_os = "macos")]
        let cmd = "open";
        #[cfg(all(unix, not(target_os = "macos")))]
        let cmd = "xdg-open";
        if !dir.exists() {
            self.say("A pasta ainda não foi criada");
        } else if std::process::Command::new(cmd).arg(&dir).spawn().is_err() {
            self.say(format!("Não foi possível abrir {}", dir.display()));
        }
    }

    fn dialogs(&mut self, ctx: &Context) {
        let Some(mut d) = self.dialog.take() else { return };
        let mut keep = true;
        let modal = Modal::new(Id::unique("janela"))
            .backdrop_color(alpha(BG, 0.8))
            .frame(Frame::new().fill(SURFACE).stroke(Stroke::new(1.0, LINE)).corner_radius(14).inner_margin(24))
            .show(ctx, |ui| {
                ui.set_width(500.0);
                ui.spacing_mut().item_spacing.y = 10.0;
                match &mut d {
                    Dialog::Add { link, source, dir, error } => keep = self.add_dialog(ui, link, source, dir, error),
                    Dialog::Remove { hash, name, delete, seed_only } => {
                        ui.label(text("Remover torrent", display(22.0), INK));
                        ui.label(&*name);
                        if *seed_only {
                            ui.label(text("O link para de funcionar. Seus arquivos continuam onde estão.", body(13.0), DIM));
                        } else {
                            ui.checkbox(delete, "Apagar também os arquivos baixados");
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            let label = if *delete { "Remover e apagar arquivos" } else { "Remover da lista" };
                            if primary(ui, label).clicked() {
                                self.session.remove(hash, *delete);
                                keep = false;
                            }
                            keep &= !ui.button("Cancelar").clicked();
                        });
                    }
                    Dialog::Settings(s) => keep = self.settings_dialog(ui, s),
                    Dialog::Share(s) => keep = self.share_dialog(ui, s),
                }
            });
        // Um clique fora da janela não deve cancelar uma leitura longa.
        let reading = matches!(&d, Dialog::Share(s) if s.error.is_none());
        if keep && (reading || !modal.should_close()) {
            self.dialog = Some(d);
        }
    }

    fn add_dialog(&mut self, ui: &mut Ui, link: &mut String, source: &mut Option<Source>, dir: &mut PathBuf, error: &mut Option<String>) -> bool {
        let mut keep = true;
        ui.label(text("Adicionar torrent", display(22.0), INK));
        let l = ui.label(text("Link magnet", strong(13.0), DIM));
        let edit = ui.add(TextEdit::singleline(link).hint_text("magnet:?xt=urn:btih:…").desired_width(f32::INFINITY).margin(vec2(10.0, 8.0))).labelled_by(l.id);
        if edit.changed() {
            *error = None;
            *source = None;
            if !link.trim().is_empty() {
                match Source::from_magnet(link) {
                    Ok(s) => *source = Some(s),
                    Err(e) => *error = Some(format!("{e:#}")),
                }
            }
        }
        if ui.button("Escolher arquivo .torrent").clicked()
            && let Some(f) = rfd::FileDialog::new().add_filter("Torrent", &["torrent"]).pick_file()
        {
            link.clear();
            match std::fs::read(&f).map_err(Into::into).and_then(|b| Source::from_torrent(&b)) {
                Ok(s) => (*source, *error) = (Some(s), None),
                Err(e) => (*source, *error) = (None, Some(format!("Não foi possível abrir: {e:#}"))),
            }
        }
        if let Some(s) = source {
            Frame::new().fill(RAISED).corner_radius(8).inner_margin(12).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(elide(ui, &s.name, strong(14.0), INK, ui.available_width()));
                let info = match &s.meta {
                    Some(m) => {
                        let n = m.files.iter().filter(|f| !f.pad).count();
                        format!("{}, {n} {}, {} peças", bytes(m.total), if n == 1 { "arquivo" } else { "arquivos" }, m.pieces())
                    }
                    None => "O tamanho aparece depois de buscar os metadados".into(),
                };
                ui.label(text(info, body(12.5), DIM));
            });
        }
        folder(ui, "Salvar em", dir);
        if let Some(e) = error {
            ui.label(text(e.clone(), body(13.0), BAD));
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let go = Button::new(text("Baixar", strong(14.0), BG)).fill(INK).stroke(Stroke::NONE);
            if ui.add_enabled(source.is_some(), go).clicked()
                && let Some(s) = source.clone()
            {
                match self.session.add(s, dir.clone()) {
                    Ok(t) => {
                        self.selected = Some(t.hash);
                        keep = false;
                    }
                    Err(e) => *error = Some(format!("{e:#}")),
                }
            }
            keep &= !ui.button("Cancelar").clicked();
        });
        keep
    }

    fn share_dialog(&mut self, ui: &mut Ui, s: &mut Sharing) -> bool {
        if s.error.is_none() {
            match s.result.try_recv() {
                Ok(Ok((src, dir))) => {
                    let t = self.session.share(src, dir);
                    self.selected = Some(t.hash);
                    ui.ctx().copy_text(t.magnet().unwrap_or_default());
                    self.say("Link magnet copiado. Deixe o Quadra aberto enquanto baixam");
                    return false;
                }
                Ok(Err(e)) => s.error = Some(format!("{e:#}")),
                Err(TryRecvError::Disconnected) => s.error = Some("a leitura foi interrompida".into()),
                Err(TryRecvError::Empty) => ui.ctx().request_repaint_after(Duration::from_millis(50)),
            }
        }
        ui.label(text("Compartilhar", display(22.0), INK));
        ui.label(elide(ui, &s.name, strong(14.0), INK, ui.available_width()));
        if let Some(e) = &s.error {
            ui.label(text(format!("Não foi possível compartilhar: {e}"), body(13.0), BAD));
            return !ui.button("Fechar").clicked();
        }
        let (done, total) = (s.progress.done.load(Relaxed), s.progress.total.load(Relaxed));
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
        ui.painter().rect_filled(r, 3.0, RAISED);
        let part = done as f32 / total.max(1) as f32;
        ui.painter().rect_filled(Rect::from_min_size(r.min, vec2(r.width() * part, r.height())), 3.0, INK);
        let info = if total == 0 { "Listando os arquivos".into() } else { format!("Lendo {} de {}. O link é copiado ao terminar.", bytes(done), bytes(total)) };
        ui.label(text(info, body(12.5), DIM));
        ui.add_space(6.0);
        !ui.button("Cancelar").clicked()
    }

    fn settings_dialog(&mut self, ui: &mut Ui, s: &mut Settings) -> bool {
        let mut keep = true;
        ui.label(text("Opções", display(22.0), INK));
        folder(ui, "Pasta padrão", &mut s.dir);
        ui.label(text("Como dividir o trabalho", strong(13.0), DIM));
        ui.spacing_mut().interact_size.y = 24.0;
        ui.spacing_mut().icon_spacing = 9.0;
        for (m, name, hint) in [
            (Mode::Territorios, "Uma parte para cada motor", "Divide o que falta em trechos iguais. Quem termina ajuda os outros."),
            (Mode::Raras, "Peças raras primeiro", "Todos buscam o que poucos peers têm. Bom para torrents com poucas fontes."),
            (Mode::Sequencial, "Do início ao fim", "Os motores se revezam em ordem. Bom para abrir o arquivo antes de terminar."),
        ] {
            ui.radio_value(&mut s.mode, m, name).on_hover_text(hint);
        }
        ui.add_space(2.0);
        Grid::new("opcoes").num_columns(2).spacing([24.0, 10.0]).show(ui, |ui| {
            let row = |ui: &mut Ui, name: &str, w: DragValue| {
                let l = ui.label(name);
                ui.add_sized([110.0, 28.0], w).labelled_by(l.id);
                ui.end_row();
            };
            row(ui, "Motores ao começar", DragValue::new(&mut s.engines).range(1..=MOTORES));
            row(ui, "Conexões por motor", DragValue::new(&mut s.peers_per_engine).range(5..=200));
            row(ui, "Limite de download (0 = livre)", DragValue::new(&mut s.down_kib).suffix(" KiB/s").speed(20).range(0..=10_000_000));
            row(ui, "Limite de envio (0 = livre)", DragValue::new(&mut s.up_kib).suffix(" KiB/s").speed(20).range(0..=10_000_000));
            row(ui, "Primeira porta (ao reabrir)", DragValue::new(&mut s.port).range(1024..=65500));
        });
        ui.checkbox(&mut s.auto, format!("Ligar mais motores se houver banda livre (até {MOTORES})"))
            .on_hover_text("Testa um motor a mais de cada vez e só mantém se a velocidade aumentar.");
        ui.checkbox(&mut s.share_peers, "Vários motores podem usar o mesmo peer")
            .on_hover_text("Cada motor conecta pela própria porta. Muitos peers aceitam só uma conexão por IP; nesse caso o motor procura outro. Nunca é usado em torrents privados.");
        ui.checkbox(&mut s.reread, "Reler cada peça do disco depois de gravar");
        ui.checkbox(&mut s.dht, "Procurar peers também pela rede DHT").on_hover_text("Se estava desligada, começa a valer ao reabrir o programa.");
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if primary(ui, "Salvar opções").clicked() {
                self.session.configure(s.clone());
                keep = false;
            }
            keep &= !ui.button("Cancelar").clicked();
        });
        keep
    }

    fn draw_toast(&mut self, ctx: &Context) {
        let Some((s, at)) = &self.toast else { return };
        if at.elapsed() > Duration::from_secs(4) {
            self.toast = None;
            return;
        }
        Area::new(Id::unique("aviso")).order(Order::Tooltip).anchor(Align2::CENTER_BOTTOM, vec2(0.0, -24.0)).show(ctx, |ui| {
            Frame::new().fill(INK).corner_radius(10).inner_margin(Margin::symmetric(16, 10)).show(ui, |ui| {
                ui.label(text(s.clone(), strong(13.5), BG));
            });
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        self.show(ui);
    }
}

fn folder(ui: &mut Ui, label: &str, dir: &mut PathBuf) {
    ui.label(text(label, strong(13.0), DIM));
    ui.horizontal(|ui| {
        let g = elide(ui, &dir.to_string_lossy(), body(14.0), INK, ui.available_width() - 110.0);
        ui.label(g);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.button("Alterar").clicked()
                && let Some(d) = rfd::FileDialog::new().set_directory(&*dir).pick_folder()
            {
                *dir = d;
            }
        });
    });
}

/// Célula de tabela: texto cortado numa largura fixa.
fn col(ui: &mut Ui, w: f32, s: &str, color: Color32) {
    let (r, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
    let g = elide(ui, s, body(13.0), color, w - 6.0);
    ui.painter().galley(pos2(r.left(), r.center().y - g.size().y / 2.0), g, color);
}

fn peers_table(ui: &mut Ui, peers: &[Arc<crate::peer::PeerShared>], pieces: usize) {
    if peers.is_empty() {
        ui.label(text("Nenhum peer conectado no momento.", body(13.0), DIM));
        return;
    }
    let mut list = peers.to_vec();
    list.sort_by_key(|p| (p.engine, p.addr));
    let rest = (ui.available_width() - 510.0).max(140.0);
    let widths = [92.0, 190.0, rest, 62.0, 90.0];
    ui.spacing_mut().item_spacing.x = 0.0;
    ui.horizontal(|ui| {
        for (w, s) in widths.iter().zip(["Motor", "Endereço", "Cliente", "Tem", "Recebe"]) {
            col(ui, *w, s, DIM);
        }
        ui.label(text("Envia", body(13.0), DIM));
    });
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, list.len(), |ui, rows| {
        for p in &list[rows] {
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(16.0, 22.0), Sense::hover());
                ui.painter().rect_filled(Rect::from_center_size(r.center() - vec2(3.0, 0.0), vec2(10.0, 10.0)), 2.0, ENGINE[p.engine]);
                col(ui, widths[0] - 16.0, &format!("Motor {}", p.engine + 1), INK);
                col(ui, widths[1], &p.addr.to_string(), INK);
                col(ui, widths[2], &p.client.lock().unwrap(), INK);
                col(ui, widths[3], &format!("{}%", p.have.load(Relaxed) * 100 / pieces.max(1)), DIM);
                col(ui, widths[4], &rate(p.rate_down.load(Relaxed)), INK);
                ui.label(text(rate(p.rate_up.load(Relaxed)), body(13.0), DIM));
            });
        }
    });
}

fn trackers(ui: &mut Ui, t: &Torrent) {
    let list = t.inner.lock().unwrap().trackers.clone();
    ui.label(text(format!("{} endereços conhecidos, somando trackers, DHT e outros peers.", t.pool.lock().unwrap().len()), body(13.0), DIM));
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        for k in list {
            ui.horizontal(|ui| {
                let w = ui.available_width();
                col(ui, w * 0.5, &k.url, INK);
                col(ui, w * 0.48, &k.state, if k.ok == Some(false) { BAD } else { DIM });
            });
        }
    });
}

fn log(ui: &mut Ui, t: &Torrent) {
    let lines: Vec<_> = t.inner.lock().unwrap().log.iter().rev().cloned().collect();
    ScrollArea::vertical().auto_shrink(false).show_rows(ui, 22.0, lines.len(), |ui, rows| {
        for l in &lines[rows] {
            ui.horizontal(|ui| {
                let ago = SystemTime::now().duration_since(l.at).unwrap_or_default().as_secs();
                let when = if ago < 60 { format!("há {ago} s") } else if ago < 3600 { format!("há {} min", ago / 60) } else { format!("há {} h", ago / 3600) };
                col(ui, 72.0, &when, DIM);
                let (r, _) = ui.allocate_exact_size(vec2(12.0, 22.0), Sense::hover());
                if let Some(e) = l.engine {
                    ui.painter().rect_filled(Rect::from_center_size(r.center(), vec2(10.0, 10.0)), 2.0, ENGINE[e]);
                }
                col(ui, 64.0, &l.engine.map(|e| format!("Motor {}", e + 1)).unwrap_or_default(), DIM);
                let w = ui.available_width();
                col(ui, w, &l.text, if l.kind == Kind::Bad { BAD } else { INK });
            });
        }
    });
}
