//! Abre a interface de verdade, sem janela, durante um download local.
//! As imagens ficam em target/telas para conferência visual.
use eframe::egui::{Vec2, vec2};
use egui_kittest::{Harness, kittest::Queryable};
use quadra::meta::{Source, sha1};
use quadra::session::Session;
use quadra::torrent::{Settings, Status};
use quadra::ui::{App, style};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PIECE: usize = 32 * 1024;

fn torrent(dir: &Path, name: &str, len: usize, seed: u8) -> Vec<u8> {
    let data: Vec<u8> = (0..len).map(|i| (i.wrapping_mul(31) >> 3) as u8 ^ (i / PIECE) as u8 ^ seed).collect();
    std::fs::create_dir_all(dir.join(name)).unwrap();
    let parts = [("video.mkv", len * 9 / 10), ("legendas.srt", len / 50), ("leia-me.txt", len - len * 9 / 10 - len / 50)];
    let (mut at, mut list) = (0, String::new());
    for (f, n) in parts {
        std::fs::write(dir.join(name).join(f), &data[at..at + n]).unwrap();
        list += &format!("d6:lengthi{n}e4:pathl{}:{f}ee", f.len());
        at += n;
    }
    let h: Vec<u8> = data.chunks(PIECE).flat_map(sha1).collect();
    let mut t = format!("d4:infod5:filesl{list}e4:name{}:{name}12:piece lengthi{PIECE}e6:pieces{}:", name.len(), h.len()).into_bytes();
    t.extend(h);
    t.extend(b"ee");
    t
}

fn shot(h: &mut Harness, name: &str) {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/telas");
    std::fs::create_dir_all(&dir).unwrap();
    h.render().unwrap().save(dir.join(format!("{name}.png"))).unwrap();
}
fn live(h: &mut Harness, secs: f32) {
    let start = Instant::now();
    while start.elapsed().as_secs_f32() < secs {
        h.step();
        std::thread::sleep(Duration::from_millis(16));
    }
}
fn harness(size: Vec2, mut app: App) -> Harness<'static> {
    let mut ready = false;
    Harness::builder().with_size(size).wgpu().build_ui(move |ui| {
        if !std::mem::replace(&mut ready, true) {
            style::install(ui.ctx());
            return; // as fontes entram no quadro seguinte
        }
        app.show(ui)
    })
}

#[test]
fn telas_durante_um_download() {
    let root = std::env::temp_dir().join(format!("quadra-tela-{:08x}", rand::random::<u32>()));
    let cfg = |d: &str| {
        let dir = root.join(d);
        std::fs::create_dir_all(&dir).unwrap();
        Settings { dir, port: 0, dht: false, ..Default::default() }
    };
    let (ca, cb) = (cfg("a"), Settings { down_kib: 1450, ..cfg("b") });
    let a = Session::open(root.join("da"), Some(ca.clone())).unwrap();
    let big = torrent(&ca.dir, "Curso de fotografia em campo", 28_000_000, 1);
    let small = torrent(&ca.dir, "Acervo de partituras", 1_500_000, 2);
    for t in [&big, &small] {
        let t = a.add(Source::from_torrent(t).unwrap(), ca.dir.clone()).unwrap();
        while t.inner.lock().unwrap().status != Status::Seeding {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let b = Session::open(root.join("db"), Some(cb.clone())).unwrap();
    for t in [&small, &big] {
        let mut s = Source::from_torrent(t).unwrap();
        s.peers = vec![format!("127.0.0.1:{}", a.shared.port(0)).parse().unwrap()];
        b.add(s, cb.dir.clone()).unwrap();
        std::thread::sleep(Duration::from_millis(1200));
    }
    let b_active = b.torrents()[1].clone();
    let mut h = harness(vec2(1240.0, 820.0), App::new(b));
    live(&mut h, 1.0);
    h.get_by_label("Curso de fotografia em campo").click();
    live(&mut h, 9.0);
    shot(&mut h, "1-download");
    for (tab, file) in [("Arquivos", "2-arquivos"), ("Peers", "3-peers"), ("Registro", "4-registro")] {
        h.get_by_label(tab).click();
        live(&mut h, 0.4);
        shot(&mut h, file);
    }
    b_active.set_active(8);
    h.get_by_label("Velocidade").click();
    live(&mut h, 1.5);
    shot(&mut h, "9-oito-motores");
    b_active.set_active(4);
    h.get_by_label("Opções").click();
    live(&mut h, 0.4);
    shot(&mut h, "5-opcoes");
    h.get_by_label("Cancelar").click();
    live(&mut h, 0.2);
    h.get_by_label("Pausar").click();
    live(&mut h, 0.3);
    h.set_size(vec2(980.0, 660.0));
    live(&mut h, 0.4);
    assert!(h.query_by_label("Continuar").is_some(), "pausar deveria oferecer Continuar");
    shot(&mut h, "6-minima-pausado");
    drop(h);
    drop(b_active);
    drop(a);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn tela_vazia_e_adicionar() {
    let root = std::env::temp_dir().join(format!("quadra-vazia-{:08x}", rand::random::<u32>()));
    let cfg = Settings { dir: root.clone(), port: 0, dht: false, ..Default::default() };
    let mut h = harness(vec2(1240.0, 820.0), App::new(Session::open(root.join("d"), Some(cfg)).unwrap()));
    live(&mut h, 0.3);
    shot(&mut h, "7-vazia");
    let link = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Exemplo";
    h.event(eframe::egui::Event::Paste(link.into()));
    live(&mut h, 0.3);
    shot(&mut h, "8-adicionar");
    h.get_by_label("Baixar").click();
    live(&mut h, 0.4);
    assert!(h.query_all_by_label("Exemplo").count() > 0, "o torrent deveria aparecer na lista");
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn compartilhar_uma_pasta_solta_na_janela() {
    let root = std::env::temp_dir().join(format!("quadra-soltar-{:08x}", rand::random::<u32>()));
    let folder = root.join("Fotos da viagem");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("praia.jpg"), vec![5; 3_000_000]).unwrap();
    let cfg = Settings { dir: root.clone(), port: 0, dht: false, trackers: vec![], ..Default::default() };
    let mut app = App::new(Session::open(root.join("d"), Some(cfg)).unwrap());
    // O harness já roda quadros ao ser criado; só depois a pasta é "solta".
    let drop_now = std::rc::Rc::new(std::cell::Cell::new(false));
    let (go, mut ready) = (drop_now.clone(), false);
    let mut h = Harness::builder().with_size(vec2(980.0, 660.0)).wgpu().build_ui(move |ui| {
        if !std::mem::replace(&mut ready, true) {
            style::install(ui.ctx());
            return;
        }
        if go.take() {
            app.open_input(&folder.to_string_lossy());
        }
        app.show(ui)
    });
    live(&mut h, 0.2);
    drop_now.set(true);
    let start = Instant::now();
    let mut copied = None;
    while copied.is_none() && start.elapsed() < Duration::from_secs(20) {
        h.step();
        copied = h.output().platform_output.commands.iter().find_map(|c| match c {
            eframe::egui::OutputCommand::CopyText(s) => Some(s.clone()),
            _ => None,
        });
        std::thread::sleep(Duration::from_millis(5));
    }
    let link = copied.expect("o link deveria ir para a área de transferência");
    assert!(link.starts_with("magnet:?xt=urn:btih:") && link.contains("dn=Fotos%20da%20viagem"), "{link}");
    live(&mut h, 0.8);
    assert!(h.query_by_label("Copiar link magnet").is_some());
    shot(&mut h, "10-compartilhado");
    h.get_by_label("Remover").click();
    live(&mut h, 0.3);
    assert!(h.query_by_label("Apagar também os arquivos baixados").is_none(), "nunca oferecer apagar os originais");
    drop(h);
    let _ = std::fs::remove_dir_all(root);
}
