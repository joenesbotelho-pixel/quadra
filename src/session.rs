//! Sessão: runtime, portas dos motores, lista de torrents e gravação do estado.
use crate::MOTORES;
use crate::limiter::Limiter;
use crate::meta::{Hash, Meta, Source, hex, unhex};
use crate::torrent::{DO_DISCO, Run, Settings, Shared, Status, Torrent, TrackerInfo};
use crate::{peer, wire};
use anyhow::{Context, Result, bail};
use bytes::BytesMut;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

type List = Arc<Mutex<Vec<Arc<Torrent>>>>;

pub struct Session {
    rt: Option<tokio::runtime::Runtime>,
    /// Um runtime de uma thread só para cada motor.
    motors: Vec<tokio::runtime::Runtime>,
    pub shared: Arc<Shared>,
    list: List,
    data: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct SavedTorrent {
    hash: String,
    name: String,
    trackers: Vec<String>,
    dir: PathBuf,
    paused: bool,
    checked: bool,
    owner: String,
    files: Vec<bool>,
    downloaded: u64,
    uploaded: u64,
    #[serde(default)]
    seed_only: bool,
}
#[derive(Serialize, Deserialize, Default)]
struct Saved {
    /// Ausente na versão 0.1, em que 5 significava "já estava no disco".
    #[serde(default)]
    formato: u32,
    settings: Settings,
    torrents: Vec<SavedTorrent>,
}

pub fn default_data_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from);
    base.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))).unwrap_or_default().join("Quadra")
}

impl Session {
    /// Abre a sessão guardada em `data`. `settings` substitui as opções salvas.
    pub fn open(data: PathBuf, settings: Option<Settings>) -> Result<Session> {
        std::fs::create_dir_all(&data).context("não foi possível criar a pasta de dados")?;
        let file = data.join("session.json");
        let mut saved = match std::fs::read(&file) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
                // Guarda o arquivo ilegível em vez de sobrescrever.
                let _ = std::fs::rename(&file, data.join("session.json.corrompido"));
                Saved::default()
            }),
            Err(_) => Saved::default(),
        };
        if let Some(s) = settings {
            saved.settings = s;
        }
        let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
        let motors = (1..=MOTORES)
            .map(|n| tokio::runtime::Builder::new_multi_thread().worker_threads(1).thread_name(format!("motor-{n}")).enable_all().build())
            .collect::<std::io::Result<Vec<_>>>()?;
        let cfg = saved.settings.clone();
        let shared = Arc::new(Shared {
            ports: Default::default(),
            ids: std::array::from_fn(|_| {
                let mut id: Hash = rand::random();
                id[..8].copy_from_slice(b"-QD1000-");
                id
            }),
            down: Limiter::new(cfg.down_kib * 1024),
            up: Limiter::new(cfg.up_kib * 1024),
            http: reqwest::Client::builder().user_agent(concat!("Quadra/", env!("CARGO_PKG_VERSION"))).build()?,
            dht: OnceLock::new(),
            rt: rt.handle().clone(),
            motors: motors.iter().map(|m| m.handle().clone()).collect(),
            dirty: AtomicBool::new(false),
            settings: RwLock::new(cfg.clone()),
            report: data.join("diagnostico.txt"),
        });
        let list: List = Default::default();

        let mut next = cfg.port;
        for e in 0..MOTORES {
            let l = motors[e].block_on(async {
                for _ in 0..50 {
                    if cfg.port != 0 {
                        next = next.checked_add(1).unwrap_or(20000);
                    }
                    let port = if cfg.port == 0 { 0 } else { next - 1 };
                    if let Ok(l) = TcpListener::bind(("0.0.0.0", port)).await {
                        return Ok(l);
                    }
                }
                bail!("nenhuma porta livre perto de {}", cfg.port)
            })?;
            shared.ports[e].store(l.local_addr()?.port(), Relaxed);
            motors[e].spawn(listen(l, e, list.clone(), shared.clone()));
        }
        if cfg.dht {
            let s = shared.clone();
            rt.spawn_blocking(move || {
                if let Ok(d) = mainline::Dht::client() {
                    let _ = s.dht.set(d.as_async());
                }
            });
        }

        let session = Session { rt: Some(rt), motors, shared, list, data };
        for mut s in saved.torrents {
            if saved.formato == 0 {
                let old = unhex(&s.owner).unwrap_or_default();
                s.owner = hex(&old.iter().map(|o| if *o == 5 { DO_DISCO } else { *o }).collect::<Vec<_>>());
            }
            if let Err(e) = session.restore(s) {
                eprintln!("torrent ignorado: {e:#}");
            }
        }
        Ok(session)
    }

    fn restore(&self, s: SavedTorrent) -> Result<()> {
        let info_hash = unhex(&s.hash).and_then(|h| Hash::try_from(h).ok()).context("hash inválido")?;
        let meta = std::fs::read(self.data.join(format!("{}.info", s.hash))).ok().and_then(|b| Meta::from_info(&b).ok());
        let meta = meta.filter(|m| m.info_hash == info_hash);
        let src = Source { info_hash, name: s.name, trackers: s.trackers, peers: vec![], meta };
        let t = Torrent::new(self.shared.clone(), src, s.dir);
        {
            let mut i = t.inner.lock().unwrap();
            if let Some(m) = i.meta.clone() {
                if let Some(o) = unhex(&s.owner).filter(|o| o.len() == m.pieces() && o.iter().all(|v| *v <= MOTORES as u8 || *v == DO_DISCO)) {
                    i.owner = o;
                    i.checked = s.checked;
                }
                if s.files.len() == m.files.len() {
                    i.files = s.files;
                }
            }
            i.base_down = s.downloaded;
            i.base_up = s.uploaded;
            i.seed_only = s.seed_only;
        }
        self.list.lock().unwrap().push(t.clone());
        if !s.paused {
            t.start();
        }
        Ok(())
    }

    pub fn torrents(&self) -> Vec<Arc<Torrent>> {
        self.list.lock().unwrap().clone()
    }

    pub fn add(&self, src: Source, dir: PathBuf) -> Result<Arc<Torrent>> {
        let t = {
            let mut l = self.list.lock().unwrap();
            if l.iter().any(|t| t.hash == src.info_hash) {
                bail!("este torrent já está na lista");
            }
            let t = Torrent::new(self.shared.clone(), src, dir);
            l.push(t.clone());
            t
        };
        t.start();
        Ok(t)
    }

    /// Compartilha arquivos que já estão em `dir`, vindos de `create::from_path`.
    /// Se já estavam na lista, devolve o torrent existente.
    pub fn share(&self, src: Source, dir: PathBuf) -> Arc<Torrent> {
        let mut l = self.list.lock().unwrap();
        if let Some(t) = l.iter().find(|t| t.hash == src.info_hash).cloned() {
            drop(l);
            let idle = matches!(t.inner.lock().unwrap().status, Status::Paused | Status::Error(_));
            if idle {
                t.start();
            }
            return t;
        }
        let t = Torrent::new(self.shared.clone(), src, dir);
        {
            let mut i = t.inner.lock().unwrap();
            i.owner.fill(DO_DISCO);
            (i.checked, i.seed_only, i.just_hashed) = (true, true, true);
        }
        l.push(t.clone());
        drop(l);
        t.start();
        t
    }

    /// Tira da lista. Com `delete`, apaga também os arquivos do torrent.
    pub fn remove(&self, hash: &Hash, delete: bool) {
        let mut l = self.list.lock().unwrap();
        let Some(at) = l.iter().position(|t| t.hash == *hash) else { return };
        let t = l.remove(at);
        drop(l);
        let had_data = t.inner.lock().unwrap().checked;
        t.stop();
        let _ = std::fs::remove_file(self.data.join(format!("{}.info", hex(hash))));
        self.shared.dirty.store(true, Relaxed);
        if !delete || !had_data {
            return;
        }
        let (meta, dir) = {
            let i = t.inner.lock().unwrap();
            (i.meta.clone(), i.dir.clone())
        };
        let Some(meta) = meta else { return };
        self.shared.rt.spawn_blocking(move || {
            // Dá tempo de os motores soltarem os arquivos.
            std::thread::sleep(Duration::from_millis(700));
            for f in meta.files.iter().filter(|f| !f.pad) {
                let _ = std::fs::remove_file(dir.join(&f.path));
            }
            // Só pastas que ficaram vazias; arquivos de outra origem são preservados.
            let mut dirs: Vec<PathBuf> =
                meta.files.iter().flat_map(|f| f.path.ancestors().skip(1).filter(|p| !p.as_os_str().is_empty()).map(Path::to_path_buf)).collect();
            dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
            dirs.dedup();
            for d in dirs {
                let _ = std::fs::remove_dir(dir.join(d));
            }
        });
    }

    pub fn configure(&self, new: Settings) {
        let old = std::mem::replace(&mut *self.shared.settings.write().unwrap(), new.clone());
        self.shared.down.set(new.down_kib * 1024);
        self.shared.up.set(new.up_kib * 1024);
        self.shared.dirty.store(true, Relaxed);
        for t in self.torrents() {
            if (old.engines, old.auto) != (new.engines, new.auto) {
                t.set_active(new.engines);
            }
            let run = t.inner.lock().unwrap().run.clone();
            if let Some(run) = run {
                run.swarm.lock().unwrap().set_mode(new.mode);
            }
        }
    }

    pub fn save_if_dirty(&self) -> Result<()> {
        if !self.shared.dirty.swap(false, Relaxed) {
            return Ok(());
        }
        let r = self.save();
        if r.is_err() {
            self.shared.dirty.store(true, Relaxed);
        }
        r
    }

    fn save(&self) -> Result<()> {
        let mut out = Saved { formato: 1, settings: self.shared.settings.read().unwrap().clone(), torrents: vec![] };
        for t in self.torrents() {
            let i = t.inner.lock().unwrap();
            let hash = hex(&t.hash);
            if let Some(m) = &i.meta {
                let p = self.data.join(format!("{hash}.info"));
                if !p.exists() {
                    std::fs::write(p, &m.info)?;
                }
            }
            let sum = |f: fn(&crate::torrent::EngineStat) -> u64| t.engines.iter().map(f).sum::<u64>();
            out.torrents.push(SavedTorrent {
                hash,
                name: i.name.clone(),
                trackers: i.trackers.iter().map(|t: &TrackerInfo| t.url.clone()).collect(),
                dir: i.dir.clone(),
                paused: i.status == Status::Paused,
                checked: i.checked,
                owner: hex(&i.owner),
                files: i.files.clone(),
                downloaded: i.base_down + sum(|e| e.down.load(Relaxed)),
                uploaded: i.base_up + sum(|e| e.up.load(Relaxed)),
                seed_only: i.seed_only,
            });
        }
        // Grava ao lado e troca, para uma queda de energia não corromper o estado.
        let tmp = self.data.join("session.json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&out)?)?;
        std::fs::rename(tmp, self.data.join("session.json"))?;
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.save();
        for t in self.torrents() {
            t.stop();
        }
        if let Some(rt) = self.rt.take() {
            // Tempo para avisar os trackers da saída.
            rt.shutdown_timeout(Duration::from_millis(1500));
        }
        for m in self.motors.drain(..) {
            m.shutdown_timeout(Duration::from_millis(200));
        }
    }
}

async fn listen(l: TcpListener, engine: usize, list: List, shared: Arc<Shared>) {
    let slots = Arc::new(Semaphore::new(64));
    let learning = Arc::new(Semaphore::new(32));
    loop {
        let Ok((s, addr)) = l.accept().await else {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else { continue };
        let (list, shared, learning) = (list.clone(), shared.clone(), learning.clone());
        tokio::spawn(async move {
            // A vaga vale só para o aperto de mãos.
            let ready = accept(s, engine, &list, &shared, addr).await;
            drop(slot);
            if let Ok((t, run, mut s, h)) = ready {
                let (run, early) = match run {
                    Some(run) => (run, BytesMut::new()),
                    None => {
                        let Ok(_slot) = learning.try_acquire() else { return };
                        let Ok(r) = learn(&t, &mut s, &h, engine).await else { return };
                        r
                    }
                };
                // A porta de um motor desligado continua atendendo pelos ativos.
                let engine = engine % t.active.load(Relaxed);
                let motor = shared.motors[engine].clone();
                motor.spawn(peer::drive(t, run, engine, addr, s, h.peer_id, h.extended, true, early));
            }
        });
    }
}

/// Sem `Run`, o torrent ainda espera os metadados.
type Accepted = (Arc<Torrent>, Option<Arc<Run>>, TcpStream, wire::Handshake);

async fn accept(mut s: TcpStream, engine: usize, list: &List, shared: &Shared, addr: std::net::SocketAddr) -> Result<Accepted> {
    s.set_nodelay(true)?;
    let h = wire::read_handshake(&mut s).await?;
    let t = list.lock().unwrap().iter().find(|t| t.hash == h.hash).cloned().context("torrent desconhecido")?;
    let run = {
        let i = t.inner.lock().unwrap();
        if i.run.is_none() && i.status != Status::Metadata {
            bail!("torrent parado");
        }
        i.run.clone()
    };
    if shared.ids.contains(&h.peer_id) || t.pool.lock().unwrap().is_banned(&addr) {
        bail!("recusado");
    }
    if run.as_ref().is_some_and(|r| !t.room_for_incoming(r, engine % t.active.load(Relaxed))) {
        bail!("motor cheio");
    }
    s.write_all(&wire::handshake(&h.hash, &shared.ids[engine])).await?;
    Ok((t, run, s, h))
}

/// Pede os metadados a quem conectou em nós. Atrás de um roteador, quem compartilha não
/// recebe conexões: esta pode ser a única forma de obtê-los. Depois espera o torrent
/// ficar pronto, para continuar baixando pela mesma conexão.
async fn learn(t: &Arc<Torrent>, s: &mut TcpStream, h: &wire::Handshake, engine: usize) -> Result<(Arc<Run>, BytesMut)> {
    if !h.extended {
        bail!("peer sem suporte a metadados");
    }
    let (info, early) = wire::receive_metadata(s, &t.hash, t.shared.port(engine)).await?;
    *t.found.lock().unwrap() = Some((engine, info));
    for _ in 0..600 {
        {
            let i = t.inner.lock().unwrap();
            if let Some(run) = &i.run {
                return Ok((run.clone(), early));
            }
            if !matches!(i.status, Status::Metadata | Status::Checking) {
                bail!("torrent parado");
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("a verificação do disco demorou demais")
}
