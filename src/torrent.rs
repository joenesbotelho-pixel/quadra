//! Um torrent: quatro motores baixando e um consolidador validando.
use crate::{INICIAIS, MOTORES};
use crate::limiter::Limiter;
use crate::meta::{Hash, Meta, Source, sha1};
use crate::peer::{self, PeerShared};
use crate::pool::Pool;
use crate::scaler::{Scaler, Step};
use crate::storage::Storage;
use crate::swarm::{Mode, Piece, Staged, Swarm};
use crate::tracker::{self, Announce, Event};
use crate::wire;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

/// Dono de uma peça que já estava no disco quando o torrent foi verificado.
pub const DO_DISCO: u8 = u8::MAX;
/// Posição do dono em tabelas de `MOTORES + 1` lugares; a última é o disco.
pub fn slot(owner: u8) -> usize {
    (owner.max(1) as usize - 1).min(MOTORES)
}
pub const HISTORY: usize = 120;
/// Abaixo disto (bytes/s), nos dois sentidos, o peer só ocupa a vaga.
const IDLE: u64 = 10 * 1024;
/// Segundos entre anúncios enquanto ninguém está conectado.
const LONELY: u64 = 120;

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct Settings {
    pub dir: PathBuf,
    /// Motores ligados no início; com `auto`, também o mínimo.
    pub engines: usize,
    /// Liga mais motores enquanto isso aumentar a velocidade.
    pub auto: bool,
    /// Segundos entre as medições de banda.
    #[serde(skip)]
    pub window: u32,
    pub mode: Mode,
    /// Relê cada peça do disco depois de gravar.
    pub reread: bool,
    /// Vários motores podem conectar ao mesmo peer, cada um pela sua porta.
    pub share_peers: bool,
    pub down_kib: u64,
    pub up_kib: u64,
    pub peers_per_engine: usize,
    pub port: u16,
    pub dht: bool,
    /// Trackers públicos colocados no que é compartilhado a partir do disco.
    pub trackers: Vec<String>,
}
impl Default for Settings {
    fn default() -> Self {
        let home = std::env::var_os("USERPROFILE").or(std::env::var_os("HOME")).map(PathBuf::from).unwrap_or_default();
        Self {
            dir: home.join("Downloads"),
            engines: INICIAIS,
            auto: true,
            window: 12,
            mode: Mode::default(),
            reread: true,
            share_peers: true,
            down_kib: 0,
            up_kib: 0,
            peers_per_engine: 40,
            port: 51413,
            dht: true,
            trackers: [
                "udp://tracker.opentrackr.org:1337/announce",
                "udp://open.stealth.si:80/announce",
                "udp://tracker.torrent.eu.org:451/announce",
                "udp://exodus.desync.com:6969/announce",
            ]
            .map(String::from)
            .to_vec(),
        }
    }
}

pub struct Shared {
    pub settings: RwLock<Settings>,
    /// Medidas recentes, só para diagnóstico neste computador.
    pub report: PathBuf,
    pub ports: [AtomicU16; MOTORES],
    pub ids: [Hash; MOTORES],
    pub down: Limiter,
    pub up: Limiter,
    pub http: reqwest::Client,
    pub dht: OnceLock<mainline::async_dht::AsyncDht>,
    pub rt: tokio::runtime::Handle,
    /// Uma thread de rede por motor.
    pub motors: Vec<tokio::runtime::Handle>,
    pub dirty: AtomicBool,
}
impl Shared {
    pub fn port(&self, engine: usize) -> u16 {
        self.ports[engine].load(Relaxed)
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Status {
    Paused,
    Metadata,
    Checking,
    Downloading,
    Seeding,
    Error(String),
}

#[derive(Default)]
pub struct EngineStat {
    pub down: AtomicU64,
    pub up: AtomicU64,
    pub rate_down: AtomicU64,
    pub rate_up: AtomicU64,
    pub approved: AtomicU64,
    pub rejected: AtomicU64,
    /// Bytes que chegaram repetidos ou depois de cancelados.
    pub wasted: AtomicU64,
}

#[derive(Clone)]
pub struct TrackerInfo {
    pub url: String,
    pub state: String,
    pub ok: Option<bool>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Info,
    Good,
    Bad,
}
#[derive(Clone)]
pub struct LogLine {
    pub at: SystemTime,
    pub kind: Kind,
    pub engine: Option<usize>,
    pub text: String,
}

pub struct Inner {
    pub meta: Option<Arc<Meta>>,
    pub name: String,
    pub trackers: Vec<TrackerInfo>,
    pub dir: PathBuf,
    pub status: Status,
    /// Por peça: 0 falta, 1..=8 motor que a trouxe, `DO_DISCO` já estava lá.
    pub owner: Vec<u8>,
    pub files: Vec<bool>,
    pub run: Option<Arc<Run>>,
    pub log: VecDeque<LogLine>,
    pub history: VecDeque<[u32; MOTORES]>,
    /// Peças consolidadas há pouco, para a interface destacar.
    pub recent: VecDeque<(u32, Instant)>,
    pub base_down: u64,
    pub base_up: u64,
    pub checked: bool,
    /// Compartilhado a partir dos arquivos originais do usuário: nunca escrevemos neles.
    pub seed_only: bool,
    /// Os hashes acabaram de ser calculados: a primeira validação seria repetida.
    pub just_hashed: bool,
    token: CancellationToken,
}

/// Tudo que existe só enquanto o torrent está ativo.
pub struct Run {
    pub token: CancellationToken,
    pub meta: Arc<Meta>,
    pub storage: Storage,
    pub swarm: Mutex<Swarm>,
    pub peers: Mutex<Vec<Arc<PeerShared>>>,
    pub staged: mpsc::UnboundedSender<Staged>,
    pub done: AtomicBool,
    pub connecting: [AtomicUsize; MOTORES],
    /// Velocidade média (bytes/s) dos peers que estão enviando agora.
    pub average: AtomicU64,
}

pub struct Torrent {
    pub hash: Hash,
    pub shared: Arc<Shared>,
    pub inner: Mutex<Inner>,
    pub pool: Mutex<Pool>,
    pub engines: [EngineStat; MOTORES],
    /// Quantos motores estão ligados agora.
    pub active: AtomicUsize,
    pub have: broadcast::Sender<u32>,
    pub complete: watch::Sender<bool>,
    pub checked: AtomicUsize,
    /// Metadados trazidos por um peer que conectou em nós, e o motor que os recebeu.
    pub found: Mutex<Option<(usize, Vec<u8>)>>,
}

impl Torrent {
    pub fn new(shared: Arc<Shared>, src: Source, dir: PathBuf) -> Arc<Self> {
        let mut pool = Pool::default();
        pool.add(src.peers);
        let files = src.meta.as_ref().map(|m| vec![true; m.files.len()]).unwrap_or_default();
        let owner = src.meta.as_ref().map(|m| vec![0; m.pieces()]).unwrap_or_default();
        let trackers = src.trackers.into_iter().map(|url| TrackerInfo { url, state: "aguardando".into(), ok: None }).collect();
        Arc::new(Self {
            hash: src.info_hash,
            shared,
            inner: Mutex::new(Inner {
                meta: src.meta.map(Arc::new),
                name: src.name,
                trackers,
                dir,
                status: Status::Paused,
                owner,
                files,
                run: None,
                log: VecDeque::new(),
                history: VecDeque::new(),
                recent: VecDeque::new(),
                base_down: 0,
                base_up: 0,
                checked: false,
                seed_only: false,
                just_hashed: false,
                token: CancellationToken::new(),
            }),
            pool: Mutex::new(pool),
            engines: Default::default(),
            active: AtomicUsize::new(INICIAIS),
            have: broadcast::channel(4096).0,
            complete: watch::channel(false).0,
            checked: AtomicUsize::new(0),
            found: Mutex::default(),
        })
    }

    pub fn log(&self, kind: Kind, engine: Option<usize>, text: impl Into<String>) {
        let mut i = self.inner.lock().unwrap();
        if i.log.len() >= 400 {
            i.log.pop_front();
        }
        i.log.push_back(LogLine { at: SystemTime::now(), kind, engine, text: text.into() });
    }

    /// Liga ou desliga motores sem parar o torrent e redivide o que falta.
    pub fn set_active(&self, n: usize) {
        let n = n.clamp(1, MOTORES);
        self.active.store(n, Relaxed);
        let run = self.inner.lock().unwrap().run.clone();
        if let Some(run) = run {
            run.swarm.lock().unwrap().set_engines(n);
        }
    }

    /// Link magnet, ou `None` em torrents privados: os trackers deles levam a senha do usuário.
    pub fn magnet(&self) -> Option<String> {
        let i = self.inner.lock().unwrap();
        let private = i.meta.as_ref().is_some_and(|m| m.private);
        (!private).then(|| crate::meta::magnet(&self.hash, &i.name, i.trackers.iter().map(|t| t.url.as_str())))
    }

    pub fn start(self: &Arc<Self>) {
        self.active.store(self.shared.settings.read().unwrap().engines.clamp(1, MOTORES), Relaxed);
        let token = {
            let mut i = self.inner.lock().unwrap();
            i.token.cancel();
            i.token = CancellationToken::new();
            i.run = None;
            i.status = if i.meta.is_some() { Status::Checking } else { Status::Metadata };
            i.token.clone()
        };
        self.pool.lock().unwrap().reset();
        self.shared.dirty.store(true, Relaxed);
        let t = self.clone();
        self.shared.rt.spawn(async move {
            if let Err(e) = t.clone().main(token.clone()).await
                && !token.is_cancelled()
            {
                t.fail(&token, format!("{e:#}"));
            }
        });
    }

    pub fn stop(&self) {
        let mut i = self.inner.lock().unwrap();
        i.token.cancel();
        i.run = None;
        i.status = Status::Paused;
        i.history.clear();
        for e in &self.engines {
            e.rate_down.store(0, Relaxed);
            e.rate_up.store(0, Relaxed);
        }
        self.shared.dirty.store(true, Relaxed);
    }

    /// Descarta o que se sabe do disco e valida tudo de novo.
    pub fn recheck(self: &Arc<Self>) {
        self.stop();
        {
            let mut i = self.inner.lock().unwrap();
            i.checked = false;
        }
        self.start();
    }

    fn fail(&self, token: &CancellationToken, text: String) {
        token.cancel();
        self.log(Kind::Bad, None, text.clone());
        let mut i = self.inner.lock().unwrap();
        i.run = None;
        i.status = Status::Error(text);
    }

    pub fn wanted_pieces(meta: &Meta, files: &[bool]) -> Vec<bool> {
        let mut w = vec![false; meta.pieces()];
        for (f, _) in meta.files.iter().zip(files).filter(|(f, on)| **on && !f.pad) {
            w[meta.file_pieces(f)].fill(true);
        }
        w
    }

    pub fn set_files(self: &Arc<Self>, files: Vec<bool>) {
        let run = {
            let mut i = self.inner.lock().unwrap();
            i.files = files;
            self.shared.dirty.store(true, Relaxed);
            let Some(run) = i.run.clone() else { return };
            let w = Self::wanted_pieces(&run.meta, &i.files);
            let mut s = run.swarm.lock().unwrap();
            s.set_wanted(w);
            if !s.complete() {
                run.done.store(false, Relaxed);
                i.status = Status::Downloading;
            }
            drop(s);
            run
        };
        self.finish_if_complete(&run);
    }

    async fn main(self: Arc<Self>, token: CancellationToken) -> anyhow::Result<()> {
        self.discover(&token);
        let known = self.inner.lock().unwrap().meta.clone();
        let meta = match known {
            Some(m) => m,
            None => {
                self.log(Kind::Info, None, "Buscando os metadados do magnet com outros peers");
                let info = tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    i = self.fetch_metadata() => i,
                };
                let m = Arc::new(Meta::from_info(&info)?);
                let mut i = self.inner.lock().unwrap();
                if token.is_cancelled() {
                    return Ok(());
                }
                i.name = m.name.clone();
                i.files = vec![true; m.files.len()];
                i.owner = vec![0; m.pieces()];
                i.meta = Some(m.clone());
                i.status = Status::Checking;
                self.shared.dirty.store(true, Relaxed);
                m
            }
        };
        let dir = self.inner.lock().unwrap().dir.clone();
        let storage = Arc::new(Storage::new(meta.clone(), dir));
        let owner = self.clone().check(meta.clone(), storage.clone(), token.clone()).await?;
        if token.is_cancelled() {
            return Ok(());
        }
        // Seguir em frente trocaria os arquivos novos do usuário pela versão antiga.
        if self.inner.lock().unwrap().seed_only && owner.contains(&0) {
            anyhow::bail!("os arquivos mudaram ou saíram do lugar. Compartilhe de novo para gerar outro link");
        }
        let storage = Arc::into_inner(storage).expect("a verificação já terminou");

        let cfg = self.shared.settings.read().unwrap().clone();
        let (tx, rx) = mpsc::unbounded_channel();
        let run = {
            let mut i = self.inner.lock().unwrap();
            // `stop` cancela com esta trava; checar aqui evita ressuscitar um torrent pausado.
            if token.is_cancelled() {
                return Ok(());
            }
            let wanted = Self::wanted_pieces(&meta, &i.files);
            let swarm = Swarm::new(&meta, |p| owner[p] != 0, wanted, cfg.mode, self.active.load(Relaxed));
            i.owner = owner;
            i.checked = true;
            i.status = Status::Downloading;
            let run = Arc::new(Run {
                token: token.clone(),
                meta: meta.clone(),
                storage,
                swarm: Mutex::new(swarm),
                peers: Mutex::default(),
                staged: tx,
                done: AtomicBool::new(false),
                connecting: Default::default(),
                average: AtomicU64::new(0),
            });
            i.run = Some(run.clone());
            run
        };
        self.log_division(&run, self.active.load(Relaxed));
        self.finish_if_complete(&run);

        let mut set = JoinSet::new();
        set.spawn(self.clone().consolidate(run.clone(), rx));
        set.spawn(self.clone().tick(run.clone()));
        for e in 0..MOTORES {
            set.spawn_on(self.clone().engine(run.clone(), e), &self.shared.motors[e]);
        }
        token.cancelled().await;
        set.shutdown().await;
        Ok(())
    }

    fn log_division(&self, run: &Run, engines: usize) {
        let counts: Vec<usize> = {
            let s = run.swarm.lock().unwrap();
            (0..engines).map(|e| (0..s.state.len()).filter(|i| s.needs(*i) && s.territory[*i] as usize == e).count()).collect()
        };
        if counts.iter().sum::<usize>() > 0 {
            for (e, n) in counts.iter().enumerate() {
                self.log(Kind::Info, Some(e), format!("Recebeu {n} peças, na porta {}", self.shared.port(e)));
            }
        }
    }

    /// Validação inicial, repartida entre quatro trabalhadores.
    async fn check(self: Arc<Self>, meta: Arc<Meta>, storage: Arc<Storage>, token: CancellationToken) -> anyhow::Result<Vec<u8>> {
        self.checked.store(0, Relaxed);
        let (saved, trusted) = {
            let mut i = self.inner.lock().unwrap();
            if std::mem::take(&mut i.just_hashed) {
                return Ok(i.owner.clone());
            }
            (Arc::new(i.owner.clone()), i.checked)
        };
        let n = meta.pieces();
        if !storage.any_file_exists() {
            return Ok(vec![0; n]);
        }
        self.log(Kind::Info, None, "Validando o que já existe no disco");
        let mut set = JoinSet::new();
        for w in 0..INICIAIS {
            let (t, storage, saved, token) = (self.clone(), storage.clone(), saved.clone(), token.clone());
            set.spawn_blocking(move || {
                let mut ok = Vec::new();
                for p in (w..n).step_by(INICIAIS) {
                    if token.is_cancelled() {
                        break;
                    }
                    // Já conhecemos o estado: só conferimos o que deveria estar lá.
                    if (!trusted || saved[p] != 0) && storage.verify(p as u32) {
                        ok.push(p);
                    }
                    t.checked.fetch_add(1, Relaxed);
                }
                ok
            });
        }
        let mut owner = vec![0; n];
        while let Some(r) = set.join_next().await {
            for p in r? {
                owner[p] = if saved[p] != 0 { saved[p] } else { DO_DISCO };
            }
        }
        let ok = owner.iter().filter(|o| **o != 0).count();
        self.log(Kind::Good, None, format!("{ok} de {n} peças do disco são válidas"));
        Ok(owner)
    }

    async fn fetch_metadata(self: &Arc<Self>) -> Vec<u8> {
        let mut set: JoinSet<(SocketAddr, usize, anyhow::Result<Vec<u8>>)> = JoinSet::new();
        let mut turn = 0;
        loop {
            let found = self.found.lock().unwrap().take();
            if let Some((engine, info)) = found {
                self.pool.lock().unwrap().reset();
                self.log(Kind::Good, Some(engine), "Metadados recebidos e validados");
                return info;
            }
            while set.len() < 32 {
                let engine = turn % self.active.load(Relaxed);
                let Some(addr) = self.pool.lock().unwrap().lease(engine, false) else { break };
                turn += 1;
                let (hash, id, port) = (self.hash, self.shared.ids[engine], self.shared.port(engine));
                set.spawn(async move { (addr, engine, wire::fetch_metadata(addr, &hash, &id, port).await) });
            }
            tokio::select! {
                Some(Ok((addr, engine, r))) = set.join_next() => {
                    self.pool.lock().unwrap().release(&addr, engine, r.is_ok());
                    if let Ok(info) = r {
                        self.pool.lock().unwrap().reset();
                        self.log(Kind::Good, Some(engine), "Metadados recebidos e validados");
                        return info;
                    }
                }
                _ = sleep(Duration::from_millis(400)) => {}
            }
        }
    }

    /// Um motor: mantém suas próprias conexões e decide para quem enviar.
    async fn engine(self: Arc<Self>, run: Arc<Run>, e: usize) {
        let mut conns = JoinSet::new();
        let mut round = 0u32;
        loop {
            while conns.try_join_next().is_some() {}
            let engines = self.active.load(Relaxed);
            if e >= engines {
                sleep(Duration::from_millis(400)).await;
                continue;
            }
            // Completo, também procura quem está baixando: atrás de um roteador, quem
            // baixa não consegue chegar até nós. Uma conexão por peer já basta.
            let (max, share) = {
                let c = self.shared.settings.read().unwrap();
                (c.peers_per_engine, c.share_peers && !run.meta.private && !run.done.load(Relaxed))
            };
            // Só as conexões que nós abrimos; quem chega de fora tem limite próprio.
            let load: Vec<usize> = {
                let peers = run.peers.lock().unwrap();
                (0..MOTORES).map(|k| peers.iter().filter(|p| p.engine == k && !p.incoming).count() + run.connecting[k].load(Relaxed)).collect()
            };
            let least = load[..engines].iter().min().copied().unwrap_or(0);
            let room = load[e] < max && load[e] <= least + 2;
            for _ in 0..if room { (max - load[e]).min(3) } else { 0 } {
                if run.connecting[e].load(Relaxed) >= 16 {
                    break;
                }
                let Some(addr) = self.pool.lock().unwrap().lease(e, share) else { break };
                run.connecting[e].fetch_add(1, Relaxed);
                let (t, run) = (self.clone(), run.clone());
                conns.spawn(async move {
                    let r = wire::connect(addr, &t.hash, &t.shared.ids[e]).await;
                    run.connecting[e].fetch_sub(1, Relaxed);
                    let useful = match r {
                        // Conectamos em nós mesmos.
                        Ok((_, h)) if t.shared.ids.contains(&h.peer_id) => {
                            t.pool.lock().unwrap().ban(&addr);
                            return;
                        }
                        Ok((s, h)) => peer::drive(t.clone(), run, e, addr, s, h.peer_id, h.extended, false, Default::default()).await,
                        Err(_) => false,
                    };
                    t.pool.lock().unwrap().release(&addr, e, useful);
                });
            }
            // Reavalia a cada 10 s, ou na hora se houver vaga e alguém esperando.
            let vacancy = {
                let peers = run.peers.lock().unwrap();
                let mine = || peers.iter().filter(|p| p.engine == e && p.interested.load(Relaxed));
                let allowed = mine().filter(|p| p.allow.load(Relaxed)).count();
                allowed < 5 && allowed < mine().count()
            };
            if round % 25 == 0 || vacancy {
                self.choose_uploads(&run, e);
            }
            if round % 25 == 24 && load[e] >= max && !run.done.load(Relaxed) {
                self.replace_idle(&run, e);
            }
            round += 1;
            sleep(Duration::from_millis(400)).await;
        }
    }

    /// Motor lotado: troca peers parados por candidatos ainda não testados, três por vez.
    /// Sem isso, quem encheu as vagas primeiro ficaria nelas para sempre.
    fn replace_idle(&self, run: &Run, e: usize) {
        let fresh = self.pool.lock().unwrap().fresh();
        // Tempo para o peer nos liberar e ganhar velocidade (48 s no padrão).
        let grace = Duration::from_secs(self.shared.settings.read().unwrap().window as u64 * 4);
        let peers = run.peers.lock().unwrap();
        let mine: Vec<_> = peers.iter().filter(|p| p.engine == e && !p.incoming).collect();
        let mut idle: Vec<_> = mine
            .iter()
            .filter(|p| disposable(p.since.elapsed(), grace, p.down.load(Relaxed), p.rate_down.load(Relaxed), p.rate_up.load(Relaxed)))
            .collect();
        idle.sort_by_key(|p| p.rate_down.load(Relaxed));
        for p in idle.into_iter().take(fresh.min(3)) {
            p.replaced.store(true, Relaxed);
        }
    }

    /// Recusa quem chega quando o motor está cheio, mas solta um peer parado para que
    /// o próximo encontre vaga.
    pub fn room_for_incoming(&self, run: &Run, e: usize) -> bool {
        let (max, grace) = {
            let c = self.shared.settings.read().unwrap();
            (c.peers_per_engine, Duration::from_secs(c.window as u64 * 4))
        };
        let peers = run.peers.lock().unwrap();
        let mine: Vec<_> = peers.iter().filter(|p| p.engine == e && p.incoming).collect();
        if mine.len() < max {
            return true;
        }
        let idle = mine.iter().find(|p| disposable(p.since.elapsed(), grace, p.down.load(Relaxed), p.rate_down.load(Relaxed), p.rate_up.load(Relaxed)));
        if let Some(p) = idle {
            p.replaced.store(true, Relaxed);
        }
        false
    }

    /// Libera envio para quem mais contribui, mais uma vaga sorteada.
    fn choose_uploads(&self, run: &Run, e: usize) {
        let done = run.done.load(Relaxed);
        let mut list: Vec<Arc<PeerShared>> = run.peers.lock().unwrap().iter().filter(|p| p.engine == e).cloned().collect();
        list.retain(|p| {
            let on = p.interested.load(Relaxed);
            if !on {
                p.allow.store(false, Relaxed);
            }
            on
        });
        list.sort_by_key(|p| std::cmp::Reverse(if done { p.rate_up.load(Relaxed) } else { p.rate_down.load(Relaxed) }));
        let lucky = if list.len() > 4 { rand::random_range(4..list.len()) } else { 0 };
        for (i, p) in list.iter().enumerate() {
            p.allow.store(i < 4 || i == lucky, Relaxed);
        }
    }

    /// O consolidador: único que escreve no arquivo principal. Valida cada peça
    /// trazida por qualquer motor, grava, relê e só então avisa os demais.
    async fn consolidate(self: Arc<Self>, run: Arc<Run>, mut rx: mpsc::UnboundedReceiver<Staged>) {
        while let Some(st) = rx.recv().await {
            let reread = self.shared.settings.read().unwrap().reread;
            let r = run.clone();
            let work = tokio::task::spawn_blocking(move || {
                let valid = sha1(&st.data) == r.meta.hashes[st.piece as usize];
                let saved = if valid { r.storage.consolidate(st.piece, &st.data, reread) } else { Ok(()) };
                (st, valid, saved)
            });
            let Ok((st, valid, saved)) = work.await else { return };
            let e = st.engine;
            if !valid {
                let banned = run.swarm.lock().unwrap().reject(&st);
                self.engines[e].rejected.fetch_add(1, Relaxed);
                let to = run.swarm.lock().unwrap().territory[st.piece as usize] as usize + 1;
                self.log(Kind::Bad, Some(e), format!("Peça {} recusada: hash não confere. Passou para o motor {to}", st.piece));
                for a in banned {
                    self.pool.lock().unwrap().ban(&a);
                    self.log(Kind::Bad, Some(e), format!("Peer {a} banido por enviar dados corrompidos"));
                }
                continue;
            }
            if let Err(err) = saved {
                run.swarm.lock().unwrap().give_back(&st);
                self.fail(&run.token, format!("{err:#}"));
                return;
            }
            run.swarm.lock().unwrap().consolidated(&st);
            {
                let mut i = self.inner.lock().unwrap();
                i.owner[st.piece as usize] = e as u8 + 1;
                i.recent.push_back((st.piece, Instant::now()));
                if i.recent.len() > 200 {
                    i.recent.pop_front();
                }
            }
            self.engines[e].approved.fetch_add(1, Relaxed);
            self.shared.dirty.store(true, Relaxed);
            self.log(Kind::Good, Some(e), format!("Peça {} validada e consolidada", st.piece));
            let _ = self.have.send(st.piece);
            self.finish_if_complete(&run);
        }
    }

    fn finish_if_complete(&self, run: &Run) {
        if !run.swarm.lock().unwrap().complete() || run.done.swap(true, Relaxed) {
            return;
        }
        let files = self.inner.lock().unwrap().files.clone();
        if let Err(e) = run.storage.finish(&files) {
            self.fail(&run.token, format!("não foi possível finalizar o arquivo: {e}"));
            return;
        }
        self.log(Kind::Good, None, "Arquivo principal completo. Agora compartilhando");
        let whole = {
            let mut i = self.inner.lock().unwrap();
            if !run.token.is_cancelled() {
                i.status = Status::Seeding;
            }
            i.owner.iter().all(|o| *o != 0)
        };
        self.complete.send_replace(whole);
        self.shared.dirty.store(true, Relaxed);
    }

    async fn tick(self: Arc<Self>, run: Arc<Run>) {
        let read = |t: &Self| std::array::from_fn::<_, MOTORES, _>(|e| (t.engines[e].down.load(Relaxed), t.engines[e].up.load(Relaxed)));
        let mut before = read(&self);
        let mut helping = [false; MOTORES];
        let mut scaler = Scaler::default();
        let mut window: Vec<(u64, bool)> = Vec::new();
        let mut report = VecDeque::new();
        let mut last = (before.iter().map(|b| b.0).sum(), self.engines.iter().map(|e| e.wasted.load(Relaxed)).sum());
        let mut seconds = 0u32;
        let mut clock = tokio::time::interval(Duration::from_secs(1));
        clock.tick().await;
        loop {
            clock.tick().await;
            let now = read(&self);
            let mut row = [0; MOTORES];
            for e in 0..MOTORES {
                let s = &self.engines[e];
                let ema = |r: &AtomicU64, d: u64| r.store((r.load(Relaxed) + d) / 2, Relaxed);
                ema(&s.rate_down, now[e].0 - before[e].0);
                ema(&s.rate_up, now[e].1 - before[e].1);
                row[e] = s.rate_down.load(Relaxed) as u32;
            }
            window.push(((0..MOTORES).map(|e| now[e].0 - before[e].0).sum(), self.shared.down.saturated()));
            before = now;
            self.scale(&run, &mut scaler, &mut window);
            {
                let peers = run.peers.lock().unwrap();
                let rates: Vec<u64> = peers.iter().map(|p| p.rate_down.load(Relaxed)).filter(|r| *r > 0).collect();
                run.average.store(rates.iter().sum::<u64>() / rates.len().max(1) as u64, Relaxed);
            }
            seconds += 1;
            if seconds % 10 == 0 && !run.done.load(Relaxed) {
                self.diagnose(&run, seconds, &mut last, &mut report);
            }
            let mut news = Vec::new();
            {
                let s = run.swarm.lock().unwrap();
                for (e, on) in helping.iter_mut().enumerate() {
                    if !*on && s.assists[e] > 0 {
                        *on = true;
                        news.push(e);
                    }
                }
            }
            for e in news {
                self.log(Kind::Info, Some(e), "Sem blocos livres na própria parte: ajudando os outros motores");
            }
            let mut i = self.inner.lock().unwrap();
            i.history.push_back(row);
            if i.history.len() > HISTORY {
                i.history.pop_front();
            }
        }
    }

    /// Uma linha a cada 10 s, guardando os últimos dez minutos.
    fn diagnose(&self, run: &Run, seconds: u32, last: &mut (u64, u64), report: &mut VecDeque<String>) {
        let sum = |f: fn(&EngineStat) -> &AtomicU64| self.engines.iter().map(|e| f(e).load(Relaxed)).sum::<u64>();
        let now = (sum(|e| &e.down), sum(|e| &e.wasted));
        let mib = |n: u64| n as f64 / 1048576.0;
        let (building, waiting, full) = run.swarm.lock().unwrap().memory();
        let line = {
            let p = run.peers.lock().unwrap();
            let count = |f: &dyn Fn(&PeerShared) -> bool| p.iter().filter(|p| f(p)).count();
            format!(
                "{seconds}s recebe {:.1} MiB/s, repetido {:.1} MiB/s | montagem {:.0} MiB{}, disco {:.0} MiB | peers {}, abertos por nos {}, bloqueando {}, sem trabalho {}",
                mib(now.0.saturating_sub(last.0)) / 10.0,
                mib(now.1.saturating_sub(last.1)) / 10.0,
                mib(building as u64),
                if full { " (cheia)" } else { "" },
                mib(waiting as u64),
                p.len(),
                count(&|p| !p.incoming),
                count(&|p| p.choked_by.load(Relaxed)),
                count(&|p| !p.choked_by.load(Relaxed) && p.starved.load(Relaxed)),
            )
        };
        *last = now;
        report.push_back(line);
        if report.len() > 60 {
            report.pop_front();
        }
        let text = report.iter().map(|l| format!("{l}\n")).collect::<String>();
        let _ = std::fs::write(&self.shared.report, text);
    }

    /// Ao fim de cada janela, decide se a banda livre pede mais um motor.
    fn scale(&self, run: &Run, scaler: &mut Scaler, window: &mut Vec<(u64, bool)>) {
        let (auto, size) = {
            let c = self.shared.settings.read().unwrap();
            (c.auto, c.window.max(2) as usize)
        };
        if !auto || run.done.load(Relaxed) {
            window.clear();
            *scaler = Scaler::default();
            return;
        }
        if window.len() < size {
            return;
        }
        // A primeira metade é o tempo de o motor novo conectar; só a segunda conta.
        let recent = &window[size / 2..];
        let speed = recent.iter().map(|w| w.0).sum::<u64>() as f64 / recent.len() as f64;
        let limited = recent.iter().filter(|w| w.1).count() * 2 > recent.len();
        window.clear();
        let n = self.active.load(Relaxed);
        match scaler.step(n, MOTORES, speed, limited) {
            Step::Hold => {}
            Step::Add => {
                self.set_active(n + 1);
                self.log(Kind::Info, Some(n), format!("Ligado para testar se há banda livre (agora {:.0} KiB/s)", speed / 1024.0));
            }
            Step::Drop => {
                self.set_active(n - 1);
                self.log(Kind::Info, Some(n - 1), format!("Desligado: a velocidade não aumentou com ele ({:.0} KiB/s)", speed / 1024.0));
            }
        }
    }

    /// Procura peers: cada motor se anuncia com porta e identidade próprias.
    /// Torrents privados usam uma identidade só, como os trackers privados exigem.
    fn discover(self: &Arc<Self>, token: &CancellationToken) {
        let urls: Vec<String> = self.inner.lock().unwrap().trackers.iter().map(|t| t.url.clone()).collect();
        for (n, url) in urls.into_iter().enumerate() {
            for e in 0..MOTORES {
                let (t, token, url) = (self.clone(), token.clone(), url.clone());
                self.shared.rt.spawn(async move { t.announce_loop(token, n, url, e).await });
            }
        }
        let (t, token) = (self.clone(), token.clone());
        self.shared.rt.spawn(async move {
            tokio::select! { _ = token.cancelled() => {}, _ = t.dht_loop() => {} }
        });
    }

    /// Sem nenhuma conexão, em um torrent que não é privado.
    fn alone(&self) -> bool {
        let run = self.inner.lock().unwrap().run.clone();
        !self.is_private() && run.is_none_or(|r| r.peers.lock().unwrap().is_empty())
    }

    fn is_private(&self) -> bool {
        self.inner.lock().unwrap().meta.as_ref().is_some_and(|m| m.private)
    }

    async fn announce_loop(self: Arc<Self>, token: CancellationToken, n: usize, url: String, e: usize) {
        if e > 0 && self.is_private() {
            return;
        }
        let mut complete = self.complete.subscribe();
        complete.mark_unchanged();
        let mut event = Event::Started;
        let mut started = false;
        let mut fails = 0u32;
        tokio::select! { _ = token.cancelled() => return, _ = sleep(Duration::from_millis(e as u64 * 700)) => {} }
        // Motores extras só se anunciam depois de ligados.
        while e >= self.active.load(Relaxed) {
            tokio::select! { _ = token.cancelled() => return, _ = sleep(Duration::from_secs(1)) => {} }
        }
        loop {
            let a = self.announcement(e, event);
            let r = tokio::select! {
                _ = token.cancelled() => break,
                r = tracker::announce(&self.shared.http, &url, &a) => r,
            };
            let wait = match r {
                Ok(r) => {
                    started = true;
                    fails = 0;
                    event = Event::None;
                    let found = r.peers.len();
                    self.pool.lock().unwrap().add(r.peers);
                    if e == 0 {
                        self.tracker_state(n, format!("{} completos, {} baixando, {found} recebidos", r.seeds, r.leechers), Some(true));
                    }
                    let wait = r.interval.clamp(60, 3600);
                    // Sozinhos, perguntamos mais vezes: quem está atrás de um roteador só
                    // conecta se souber logo quem chegou depois. Um motor basta para isso.
                    if e == 0 && self.alone() { wait.min(LONELY) } else { wait }
                }
                Err(err) => {
                    fails += 1;
                    if e == 0 {
                        self.tracker_state(n, format!("{err:#}"), Some(false));
                    }
                    30 << fails.min(6)
                }
            };
            tokio::select! {
                _ = token.cancelled() => break,
                _ = sleep(Duration::from_secs(wait)) => {}
                Ok(()) = complete.changed() => if *complete.borrow_and_update() { event = Event::Completed },
            }
        }
        if started {
            let a = self.announcement(e, Event::Stopped);
            let _ = timeout(Duration::from_secs(3), tracker::announce(&self.shared.http, &url, &a)).await;
        }
    }

    fn announcement(&self, e: usize, event: Event) -> Announce {
        let i = self.inner.lock().unwrap();
        let left = match &i.meta {
            Some(m) => (0..m.pieces()).filter(|p| i.owner[*p] == 0).map(|p| m.piece_size(p as u32) as u64).sum(),
            None => 1 << 14,
        };
        let one = i.meta.as_ref().is_some_and(|m| m.private);
        // Com identidade única, ela responde pelo tráfego de todos os motores.
        let sum = |f: fn(&EngineStat) -> &AtomicU64| -> u64 {
            if one { self.engines.iter().map(|s| f(s).load(Relaxed)).sum() } else { f(&self.engines[e]).load(Relaxed) }
        };
        Announce {
            hash: self.hash,
            peer_id: self.shared.ids[e],
            port: self.shared.port(e),
            uploaded: sum(|s| &s.up),
            downloaded: sum(|s| &s.down),
            left,
            event,
        }
    }

    fn tracker_state(&self, n: usize, state: String, ok: Option<bool>) {
        if let Some(t) = self.inner.lock().unwrap().trackers.get_mut(n) {
            t.state = state;
            t.ok = ok;
        }
    }

    async fn dht_loop(self: Arc<Self>) {
        loop {
            let on = self.shared.settings.read().unwrap().dht && !self.is_private();
            let mut wait = 5;
            if let Some(dht) = self.shared.dht.get().filter(|_| on) {
                let id = mainline::Id::from(self.hash);
                let mut found = dht.get_peers(id);
                while let Ok(Some(batch)) = timeout(Duration::from_secs(30), found.next()).await {
                    self.pool.lock().unwrap().add(batch.into_iter().map(SocketAddr::V4));
                }
                for e in 0..self.active.load(Relaxed) {
                    let _ = timeout(Duration::from_secs(20), dht.announce_peer(id, Some(self.shared.port(e)))).await;
                }
                wait = if self.pool.lock().unwrap().len() < 20 { 30 } else { 300 };
            }
            sleep(Duration::from_secs(wait)).await;
        }
    }
}

/// Um peer que pode ceder a vaga: parado agora e fraco desde que conectou. Quem já
/// trouxe bastante fica, mesmo que pare por um momento.
fn disposable(age: Duration, grace: Duration, total: u64, down: u64, up: u64) -> bool {
    age > grace && down < IDLE && up < IDLE && total < IDLE * age.as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_troca_quem_nunca_rendeu() {
        let (s, grace) = (Duration::from_secs, Duration::from_secs(48));
        assert!(disposable(s(60), grace, 0, 0, 0));
        assert!(!disposable(s(30), grace, 0, 0, 0), "ainda não teve tempo");
        assert!(!disposable(s(60), grace, 200 << 20, 0, 0), "peer bom em pausa");
        assert!(!disposable(s(60), grace, 0, 0, 50 << 10), "estamos enviando para ele");
    }
}

/// Estado das peças para a interface: dono, em andamento ou esperando validação.
pub fn piece_view(i: &Inner) -> Vec<Cell> {
    let mut v: Vec<Cell> = i.owner.iter().map(|o| if *o == 0 { Cell::Missing } else { Cell::Done(*o) }).collect();
    if let Some(run) = &i.run {
        let s = run.swarm.lock().unwrap();
        for (p, e) in s.active() {
            v[p as usize] = Cell::Active(e, s.progress(p));
        }
        for (p, c) in v.iter_mut().enumerate() {
            match s.state[p] {
                Piece::Staged => *c = Cell::Staged,
                Piece::Missing if !s.wanted[p] => *c = Cell::Skipped,
                Piece::Missing => *c = Cell::Waiting(s.territory[p] as usize),
                _ => {}
            }
        }
    }
    v
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Cell {
    Missing,
    Waiting(usize),
    Skipped,
    Active(usize, f32),
    Staged,
    Done(u8),
}
