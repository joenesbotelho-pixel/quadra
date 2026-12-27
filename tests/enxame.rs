//! Sessões reais trocando dados por TCP em localhost.
use quadra::meta::{Source, sha1};
use quadra::session::Session;
use quadra::swarm::Mode;
use quadra::torrent::{DO_DISCO, Settings, Status, Torrent};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

const PIECE: usize = 64 * 1024;

struct Temp(PathBuf);
impl Temp {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("quadra-{tag}-{:08x}", rand::random::<u32>()));
        std::fs::create_dir_all(&p).unwrap();
        Temp(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn noise(n: usize) -> Vec<u8> {
    let mut v = vec![0; n];
    rand::RngCore::fill_bytes(&mut rand::rng(), &mut v);
    v
}

/// Torrent de vários arquivos; devolve os bytes do .torrent.
fn make(dir: &Path, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut all = Vec::new();
    let mut list = String::new();
    for (name, data) in files {
        let p = dir.join("pacote").join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, data).unwrap();
        all.extend_from_slice(data);
        let path: String = name.split('/').map(|c| format!("{}:{c}", c.len())).collect();
        list += &format!("d6:lengthi{}e4:pathl{path}ee", data.len());
    }
    let hashes: Vec<u8> = all.chunks(PIECE).flat_map(sha1).collect();
    let mut t = format!("d4:infod5:filesl{list}e4:name6:pacote12:piece lengthi{PIECE}e6:pieces{}:", hashes.len()).into_bytes();
    t.extend(hashes);
    t.extend(b"ee");
    t
}

fn settings(dir: &Path) -> Settings {
    Settings { dir: dir.into(), port: 0, dht: false, ..Default::default() }
}
fn open(root: &Path, name: &str, change: impl FnOnce(&mut Settings)) -> (Session, PathBuf) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = settings(&dir);
    change(&mut s);
    (Session::open(root.join(format!("{name}-dados")), Some(s)).unwrap(), dir)
}
fn wait(t: &Arc<Torrent>, secs: u64, what: &str, ok: impl Fn(&Torrent) -> bool) {
    let start = Instant::now();
    while !ok(t) {
        if start.elapsed() > Duration::from_secs(secs) {
            let i = t.inner.lock().unwrap();
            let log: Vec<_> = i.log.iter().rev().filter(|l| !l.text.starts_with("Peça")).take(15).map(|l| format!("{:?} motor {:?}: {}", l.at.elapsed().unwrap_or_default(), l.engine.map(|e| e + 1), l.text)).collect();
            let status = i.status.clone();
            let have = i.owner.iter().filter(|o| **o != 0).count();
            drop(i); // entrar em pânico com a trava derrubaria o processo inteiro
            panic!("tempo esgotado esperando {what}; {status:?}, {have} peças, {} motores; {log:#?}", t.active.load(Relaxed));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}
fn seeding(t: &Torrent) -> bool {
    t.inner.lock().unwrap().status == Status::Seeding
}
fn seed(s: &Session, torrent: &[u8], dir: &Path) -> Arc<Torrent> {
    let t = s.add(Source::from_torrent(torrent).unwrap(), dir.into()).unwrap();
    wait(&t, 20, "semeador", seeding);
    t
}
fn from_peers(torrent: &[u8], seeds: &[&Session]) -> Source {
    let mut src = Source::from_torrent(torrent).unwrap();
    src.peers = seeds.iter().map(|s| format!("127.0.0.1:{}", s.shared.port(0)).parse().unwrap()).collect();
    src
}
fn same(a: &Path, b: &Path, files: &[&str]) {
    for f in files {
        let (x, y) = (std::fs::read(a.join("pacote").join(f)).unwrap(), std::fs::read(b.join("pacote").join(f)).unwrap());
        assert!(x == y, "{f} ficou diferente do original");
    }
}

#[test]
fn quatro_motores_montam_um_arquivo_a_partir_de_um_unico_peer() {
    let tmp = Temp::new("quatro");
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let (d1, d2) = (noise(9_000_001), noise(7_000_123));
    let tor = make(&dir_a, &[("um.bin", &d1), ("sub/dois.bin", &d2), ("vazio.txt", b"")]);
    seed(&a, &tor, &dir_a);
    let (b, dir_b) = open(&tmp.0, "b", |s| s.down_kib = 5 * 1024);
    let t = b.add(from_peers(&tor, &[&a]), dir_b.clone()).unwrap();
    wait(&t, 40, "download", seeding);
    same(&dir_a, &dir_b, &["um.bin", "sub/dois.bin", "vazio.txt"]);
    let owner = t.inner.lock().unwrap().owner.clone();
    let share: Vec<usize> = (1..=4).map(|e| owner.iter().filter(|o| **o == e).count()).collect();
    println!("peças por motor: {share:?}");
    assert!(share.iter().all(|n| *n > 0), "todos os motores deveriam contribuir: {share:?}");
}

#[test]
fn magnet_e_divisao_de_varios_peers() {
    let tmp = Temp::new("magnet");
    let data = noise(6_000_000);
    let seeds: Vec<_> = (0..3).map(|i| open(&tmp.0, &format!("s{i}"), |_| {})).collect();
    let mut tor = vec![];
    for (s, d) in &seeds {
        tor = make(d, &[("x.bin", &data)]);
        seed(s, &tor, d);
    }
    let hash = quadra::meta::hex(&Source::from_torrent(&tor).unwrap().info_hash);
    let pe: String = seeds.iter().map(|(s, _)| format!("&x.pe=127.0.0.1:{}", s.shared.port(1))).collect();
    let (b, dir) = open(&tmp.0, "b", |s| s.mode = Mode::Sequencial);
    let t = b.add(Source::from_magnet(&format!("magnet:?xt=urn:btih:{hash}{pe}")).unwrap(), dir.clone()).unwrap();
    wait(&t, 40, "magnet", seeding);
    same(&seeds[0].1, &dir, &["x.bin"]);
}

#[test]
fn dados_corrompidos_nunca_entram_no_arquivo_principal() {
    let tmp = Temp::new("corrompido");
    let data = noise(6_000_000);
    let (bad, dir_bad) = open(&tmp.0, "ruim", |_| {});
    let tor = make(&dir_bad, &[("x.bin", &data)]);
    seed(&bad, &tor, &dir_bad);
    // Depois de validado, o conteúdo do peer é adulterado por fora.
    std::fs::write(dir_bad.join("pacote/x.bin"), noise(6_000_000)).unwrap();
    let (good, dir_good) = open(&tmp.0, "bom", |_| {});
    make(&dir_good, &[("x.bin", &data)]);
    seed(&good, &tor, &dir_good);

    let (b, dir) = open(&tmp.0, "b", |s| s.down_kib = 2 * 1024);
    let t = b.add(from_peers(&tor, &[&bad, &good]), dir.clone()).unwrap();
    wait(&t, 45, "download", seeding);
    same(&dir_good, &dir, &["x.bin"]);
    assert!(t.engines.iter().map(|e| e.rejected.load(Relaxed)).sum::<u64>() > 0);
    let addr = format!("127.0.0.1:{}", bad.shared.port(0)).parse().unwrap();
    assert!(t.pool.lock().unwrap().is_banned(&addr), "o peer adulterado deveria estar banido");
}

#[test]
fn retoma_validando_o_que_ja_existe() {
    let tmp = Temp::new("retoma");
    let data = noise(8_000_000);
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let tor = make(&dir_a, &[("x.bin", &data)]);
    seed(&a, &tor, &dir_a);
    let (b, dir) = open(&tmp.0, "b", |s| s.down_kib = 1024);
    let t = b.add(from_peers(&tor, &[&a]), dir.clone()).unwrap();
    let have = |t: &Torrent| t.inner.lock().unwrap().owner.iter().filter(|o| **o != 0).count();
    wait(&t, 30, "metade", |t| have(t) > 40);
    drop(t);
    drop(b);

    // Estraga uma peça que já estava pronta, como faria um disco com defeito.
    let cfg = settings(&dir);
    let state = std::fs::read_to_string(tmp.0.join("b-dados/session.json")).unwrap();
    let json: serde_json::Value = serde_json::from_str(&state).unwrap();
    let owner = quadra::meta::unhex(json["torrents"][0]["owner"].as_str().unwrap()).unwrap();
    let done = owner.iter().position(|o| *o != 0).unwrap();
    let before = owner.iter().filter(|o| **o != 0).count();
    let file = dir.join("pacote/x.bin");
    let mut raw = std::fs::read(&file).unwrap();
    raw[done * PIECE + 10] ^= 0xff;
    std::fs::write(&file, raw).unwrap();

    let b = Session::open(tmp.0.join("b-dados"), Some(cfg)).unwrap();
    let t = b.torrents()[0].clone();
    wait(&t, 20, "verificação", |t| t.inner.lock().unwrap().run.is_some());
    assert_eq!(have(&t), before - 1, "só a peça estragada deve voltar para a fila");
    t.pool.lock().unwrap().add([format!("127.0.0.1:{}", a.shared.port(2)).parse().unwrap()]);
    wait(&t, 30, "conclusão", seeding);
    same(&dir_a, &dir, &["x.bin"]);
    assert!(t.inner.lock().unwrap().owner.iter().all(|o| *o != 0 && *o != DO_DISCO));
}

#[test]
fn escolhe_arquivos_e_apaga_somente_os_seus() {
    let tmp = Temp::new("escolha");
    let (d1, d2) = (noise(3_000_000), noise(3_000_000));
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let tor = make(&dir_a, &[("quero.bin", &d1), ("nao.bin", &d2)]);
    seed(&a, &tor, &dir_a);
    let (b, dir) = open(&tmp.0, "b", |_| {});
    let t = b.add(from_peers(&tor, &[]), dir.clone()).unwrap();
    wait(&t, 10, "início", |t| t.inner.lock().unwrap().run.is_some());
    t.set_files(vec![true, false]);
    t.pool.lock().unwrap().add([format!("127.0.0.1:{}", a.shared.port(0)).parse().unwrap()]);
    wait(&t, 30, "arquivo escolhido", seeding);
    same(&dir_a, &dir, &["quero.bin"]);
    let total = t.inner.lock().unwrap().owner.len();
    let have = t.inner.lock().unwrap().owner.iter().filter(|o| **o != 0).count();
    assert!(have < total * 6 / 10, "baixou além do escolhido: {have}/{total}");

    std::fs::write(dir.join("pacote/meu.txt"), "nota pessoal").unwrap();
    b.remove(&t.hash, true);
    drop(t);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(!dir.join("pacote/quero.bin").exists());
    assert!(dir.join("pacote/meu.txt").exists(), "arquivo do usuário foi apagado");
}

#[test]
fn liga_mais_motores_quando_ha_banda_livre() {
    let tmp = Temp::new("banda");
    let data = noise(16_000_000);
    // Oito fontes lentas: cada motor extra alcança uma a mais.
    let seeds: Vec<_> = (0..8).map(|i| open(&tmp.0, &format!("s{i}"), |s| s.up_kib = 200)).collect();
    let mut tor = vec![];
    for (s, d) in &seeds {
        tor = make(d, &[("x.bin", &data)]);
        seed(s, &tor, d);
    }
    let (b, dir) = open(&tmp.0, "b", |s| {
        s.engines = 2;
        s.window = 4;
        s.peers_per_engine = 1;
        s.share_peers = false;
    });
    let all: Vec<&Session> = seeds.iter().map(|(s, _)| s).collect();
    let t = b.add(from_peers(&tor, &all), dir.clone()).unwrap();
    wait(&t, 40, "quinto motor", |t| t.active.load(Relaxed) >= 5);
    assert!(!seeding(&t), "deveria chegar a 5 motores ainda baixando");
    let conns = t.inner.lock().unwrap().run.as_ref().unwrap().peers.lock().unwrap().len();
    assert!(conns <= 8, "passou do limite de uma conexão por motor: {conns}");
    // Reduzir no meio do download não pode perder peças.
    let mut cfg = b.shared.settings.read().unwrap().clone();
    cfg.auto = false;
    cfg.engines = 3;
    b.configure(cfg);
    assert_eq!(t.active.load(Relaxed), 3);
    for s in &all {
        s.shared.up.set(0);
    }
    wait(&t, 40, "download", seeding);
    same(&seeds[0].1, &dir, &["x.bin"]);
}

#[test]
fn limite_de_envio_nao_freia_o_download() {
    let tmp = Temp::new("envio");
    let data = noise(24_000_000);
    let half = data.len() / 2 / PIECE * PIECE;
    // Cada lado tem metade, então os dois baixam e enviam pela mesma conexão.
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let tor = make(&dir_a, &[("x.bin", &data)]);
    let mut first = data.clone();
    first[half..].fill(0);
    std::fs::write(dir_a.join("pacote/x.bin"), first).unwrap();
    let ta = a.add(from_peers(&tor, &[]), dir_a.clone()).unwrap();
    let (b, dir_b) = open(&tmp.0, "b", |s| s.up_kib = 100);
    make(&dir_b, &[("x.bin", &data)]);
    let mut second = data.clone();
    second[..half].fill(0);
    std::fs::write(dir_b.join("pacote/x.bin"), second).unwrap();
    wait(&ta, 20, "verificação", |t| t.inner.lock().unwrap().run.is_some());
    let t = b.add(from_peers(&tor, &[&a]), dir_b.clone()).unwrap();
    let start = Instant::now();
    wait(&t, 25, "download com envio limitado", seeding);
    println!("12 MB em {:.1?}", start.elapsed());
}

#[test]
fn motor_cheio_troca_peer_parado_por_um_melhor() {
    let tmp = Temp::new("troca");
    let data = noise(6_000_000);
    let (slow, dir_slow) = open(&tmp.0, "lento", |s| s.up_kib = 1);
    let tor = make(&dir_slow, &[("x.bin", &data)]);
    seed(&slow, &tor, &dir_slow);
    let (fast, dir_fast) = open(&tmp.0, "rapido", |_| {});
    make(&dir_fast, &[("x.bin", &data)]);
    seed(&fast, &tor, &dir_fast);
    let (b, dir) = open(&tmp.0, "b", |s| {
        s.engines = 1;
        s.auto = false;
        s.peers_per_engine = 1;
        s.window = 3;
    });
    // O lento ocupa a única vaga antes de o rápido ser conhecido.
    let t = b.add(from_peers(&tor, &[&slow]), dir.clone()).unwrap();
    wait(&t, 10, "peer lento", |t| t.inner.lock().unwrap().run.as_ref().is_some_and(|r| !r.peers.lock().unwrap().is_empty()));
    t.pool.lock().unwrap().add([format!("127.0.0.1:{}", fast.shared.port(0)).parse().unwrap()]);
    wait(&t, 40, "troca pelo peer rápido", seeding);
    same(&dir_fast, &dir, &["x.bin"]);
}

#[test]
fn quem_chega_de_fora_nao_ocupa_a_vaga_de_quem_escolhemos() {
    let tmp = Temp::new("vagas");
    let data = noise(4_000_000);
    let (fast, dir_fast) = open(&tmp.0, "rapido", |_| {});
    let tor = make(&dir_fast, &[("x.bin", &data)]);
    seed(&fast, &tor, &dir_fast);
    let one = |s: &mut Settings| {
        s.engines = 1;
        s.auto = false;
        s.peers_per_engine = 1;
    };
    let (b, dir) = open(&tmp.0, "b", one);
    let t = b.add(from_peers(&tor, &[]), dir.clone()).unwrap();
    // Um peer sem nada para oferecer conecta em nós primeiro.
    let (empty, dir_empty) = open(&tmp.0, "vazio", one);
    empty.add(from_peers(&tor, &[&b]), dir_empty).unwrap();
    wait(&t, 15, "conexão de fora", |t| t.inner.lock().unwrap().run.as_ref().is_some_and(|r| r.peers.lock().unwrap().iter().any(|p| p.incoming)));
    t.pool.lock().unwrap().add([format!("127.0.0.1:{}", fast.shared.port(0)).parse().unwrap()]);
    wait(&t, 15, "download do peer escolhido", seeding);
    same(&dir_fast, &dir, &["x.bin"]);
}

/// Compartilha pelo mesmo caminho da interface e devolve o torrent.
fn share(s: &Session, path: &Path) -> Arc<Torrent> {
    let (src, dir) = quadra::create::from_path(path, vec![], &Default::default()).unwrap();
    let t = s.share(src, dir);
    wait(&t, 20, "compartilhar", seeding);
    t
}

#[test]
fn pasta_compartilhada_e_baixada_pelo_magnet() {
    let tmp = Temp::new("pasta");
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let files = ["ação.bin", "sub/dois.bin", "sub/vazio.txt"];
    make(&dir_a, &[(files[0], &noise(3_000_001)), (files[1], &noise(700_123)), (files[2], b"")]);
    let t = share(&a, &dir_a.join("pacote"));
    let link = format!("{}&x.pe=127.0.0.1:{}", t.magnet().unwrap(), a.shared.port(0));
    let (b, dir_b) = open(&tmp.0, "b", |_| {});
    let d = b.add(Source::from_magnet(&link).unwrap(), dir_b.clone()).unwrap();
    wait(&d, 40, "download", seeding);
    same(&dir_a, &dir_b, &files);
    // Repetir a mesma pasta não cria outro torrent.
    share(&a, &dir_a.join("pacote"));
    assert_eq!(a.torrents().len(), 1);
}

#[test]
fn quem_compartilha_vai_ate_quem_baixa() {
    let tmp = Temp::new("roteador");
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let file = dir_a.join("um arquivo.bin");
    let data = noise(2_000_000);
    std::fs::write(&file, &data).unwrap();
    let (b, dir_b) = open(&tmp.0, "b", |_| {});
    // Quem baixa não conhece nenhum endereço, como se o outro estivesse atrás de um roteador.
    let (src, dir) = quadra::create::from_path(&file, vec![], &Default::default()).unwrap();
    let d = b.add(src.clone(), dir_b.clone()).unwrap();
    let t = a.share(src, dir);
    t.pool.lock().unwrap().add([format!("127.0.0.1:{}", b.shared.port(0)).parse().unwrap()]);
    wait(&d, 40, "download", seeding);
    assert!(std::fs::read(dir_b.join("um arquivo.bin")).unwrap() == data);
}

#[test]
fn magnet_recebe_metadados_de_quem_esta_atras_de_um_roteador() {
    let tmp = Temp::new("magnet-roteador");
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let file = dir_a.join("um arquivo.bin");
    let data = noise(2_000_000);
    std::fs::write(&file, &data).unwrap();
    let t = share(&a, &file);
    // Quem baixa só tem o link e não conhece ninguém: a conexão precisa vir do outro lado.
    let (b, dir_b) = open(&tmp.0, "b", |_| {});
    let d = b.add(Source::from_magnet(&t.magnet().unwrap()).unwrap(), dir_b.clone()).unwrap();
    t.pool.lock().unwrap().add([format!("127.0.0.1:{}", b.shared.port(0)).parse().unwrap()]);
    // Menos que a espera de uma nova tentativa: a mesma conexão traz também o arquivo.
    wait(&d, 15, "download", seeding);
    assert!(d.pool.lock().unwrap().is_empty(), "quem baixa não deveria conhecer endereços");
    assert!(std::fs::read(dir_b.join("um arquivo.bin")).unwrap() == data);
}

#[test]
fn arquivo_original_alterado_nunca_e_sobrescrito() {
    let tmp = Temp::new("alterado");
    let (a, dir_a) = open(&tmp.0, "a", |_| {});
    let file = dir_a.join("texto.bin");
    std::fs::write(&file, noise(500_000)).unwrap();
    share(&a, &file);
    drop(a);
    let new = noise(400_000);
    std::fs::write(&file, &new).unwrap();
    let a = Session::open(tmp.0.join("a-dados"), None).unwrap();
    wait(&a.torrents()[0], 20, "aviso", |t| matches!(t.inner.lock().unwrap().status, Status::Error(_)));
    assert!(std::fs::read(&file).unwrap() == new);
}
