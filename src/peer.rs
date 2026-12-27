//! Uma conexão com um peer, trabalhando para um dos motores.
use crate::meta::Hash;
use crate::swarm::{Piece, Req};
use crate::torrent::{Run, Torrent};
use crate::wire::{self, BLOCK, Bits, Msg};
use crate::{bencode, tracker};
use anyhow::{Result, bail, ensure};
use bytes::BytesMut;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc;
use tokio::time::timeout;

/// Sem nenhum bloco por este tempo, os pedidos voltam para a fila.
const STALLED: Duration = Duration::from_secs(45);

pub struct PeerShared {
    pub addr: SocketAddr,
    pub engine: usize,
    pub incoming: bool,
    pub client: Mutex<String>,
    pub have: AtomicUsize,
    pub down: AtomicU64,
    pub up: AtomicU64,
    pub rate_down: AtomicU64,
    pub rate_up: AtomicU64,
    /// O peer quer algo de nós.
    pub interested: AtomicBool,
    /// O motor autoriza enviar para este peer.
    pub allow: AtomicBool,
    pub choked_by: AtomicBool,
    /// Livre para enviar, mas não achamos nenhum bloco para pedir.
    pub starved: AtomicBool,
    pub since: Instant,
    /// O motor quer esta vaga para um peer melhor.
    pub replaced: AtomicBool,
}

enum Out {
    Raw(Vec<u8>),
    /// Peça, início, tamanho e a rodada de envio em que foi pedido.
    Block(u32, u32, u32, usize),
}

struct Conn {
    t: Arc<Torrent>,
    run: Arc<Run>,
    me: Arc<PeerShared>,
    tx: mpsc::UnboundedSender<Out>,
    /// Blocos de upload. Separados de `tx` para nunca atrasarem os nossos pedidos.
    blocks: mpsc::UnboundedSender<Out>,
    /// Muda a cada choke: blocos pedidos antes dele não são mais enviados.
    round: Arc<AtomicUsize>,
    queued: Arc<AtomicUsize>,
    has: Bits,
    asked: Vec<Req>,
    last_block: Instant,
    unchoked: Instant,
    /// Última busca por blocos que voltou vazia.
    nothing: Option<Instant>,
    interested: bool,
    choking: bool,
    reqq: usize,
    /// Id que o outro lado usa para ut_metadata.
    their_meta: u8,
    first: bool,
    lost: bool,
}

/// Conduz a conexão até o fim. `early` são mensagens já recebidas do peer. Devolve `true` se ela chegou a ser útil.
pub async fn drive(t: Arc<Torrent>, run: Arc<Run>, engine: usize, addr: SocketAddr, stream: TcpStream, peer_id: Hash, ext: bool, incoming: bool, early: BytesMut) -> bool {
    debug_assert_eq!(std::thread::current().name(), Some(format!("motor-{}", engine + 1).as_str()), "conexão fora da thread do seu motor");
    let n = run.meta.pieces();
    let me = Arc::new(PeerShared {
        addr,
        engine,
        incoming,
        client: Mutex::new(wire::client_name(&peer_id)),
        have: AtomicUsize::new(0),
        down: AtomicU64::new(0),
        up: AtomicU64::new(0),
        rate_down: AtomicU64::new(0),
        rate_up: AtomicU64::new(0),
        interested: AtomicBool::new(false),
        allow: AtomicBool::new(false),
        choked_by: AtomicBool::new(true),
        starved: AtomicBool::new(false),
        since: Instant::now(),
        replaced: AtomicBool::new(false),
    });
    run.peers.lock().unwrap().push(me.clone());
    let (mut rd, mut wr) = stream.into_split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();
    let (blocks, mut blocks_rx) = mpsc::unbounded_channel::<Out>();
    let queued = Arc::new(AtomicUsize::new(0));
    let round = Arc::new(AtomicUsize::new(0));

    let writer = {
        let (t, run, me, queued, round) = (t.clone(), run.clone(), me.clone(), queued.clone(), round.clone());
        tokio::spawn(async move {
            // Mensagens de controle passam na frente, inclusive enquanto um bloco
            // espera a vez no limite de envio.
            let mut ready: Option<Out> = None;
            let mut turn = None;
            loop {
                let o = tokio::select! {
                    biased;
                    o = rx.recv() => o,
                    o = async {
                        if ready.is_none() {
                            ready = blocks_rx.recv().await;
                        }
                        if let Some(Out::Block(_, _, len, r)) = ready
                            && r == round.load(Relaxed)
                        {
                            let at = *turn.get_or_insert_with(|| t.shared.up.reserve(len as usize));
                            tokio::time::sleep_until(at).await;
                        }
                        turn = None;
                        ready.take()
                    } => o,
                };
                let Some(o) = o else { break };
                let (data, payload) = match o {
                    Out::Raw(v) => (v, 0),
                    Out::Block(p, begin, len, r) => {
                        queued.fetch_sub(1, Relaxed);
                        if r != round.load(Relaxed) {
                            continue;
                        }
                        let run = run.clone();
                        let read = tokio::task::spawn_blocking(move || {
                            let mut b = vec![0; len as usize];
                            run.storage.read(p as u64 * run.meta.piece_len as u64 + begin as u64, &mut b).map(|_| b)
                        });
                        let Ok(Ok(b)) = read.await else { break };
                        (wire::piece(p, begin, &b), len as u64)
                    }
                };
                if !matches!(timeout(Duration::from_secs(60), wr.write_all(&data)).await, Ok(Ok(()))) {
                    break;
                }
                me.up.fetch_add(payload, Relaxed);
                t.engines[engine].up.fetch_add(payload, Relaxed);
            }
        })
    };

    let mut c = Conn {
        has: Bits::new(n),
        asked: Vec::new(),
        last_block: Instant::now(),
        unchoked: Instant::now(),
        nothing: None,
        interested: false,
        choking: true,
        reqq: 250,
        their_meta: 0,
        first: true,
        lost: false,
        t,
        run,
        me,
        tx,
        blocks,
        round,
        queued,
    };
    let result = tokio::select! {
        _ = c.run.token.clone().cancelled_owned() => Ok(()),
        r = c.serve(&mut rd, ext, early) => r,
    };
    writer.abort();
    // Tudo que este peer devia volta para a fila do motor.
    {
        let mut s = c.run.swarm.lock().unwrap();
        s.release(&c.asked);
        for i in 0..n {
            if c.has.get(i) {
                s.avail[i] = s.avail[i].saturating_sub(1);
            }
        }
    }
    c.run.peers.lock().unwrap().retain(|p| !Arc::ptr_eq(p, &c.me));
    let _ = result; // Peers caem o tempo todo; não é um erro do torrent.
    // Quem foi trocado volta para o fim da fila de candidatos.
    if c.me.replaced.load(Relaxed) {
        return false;
    }
    c.me.down.load(Relaxed) > 0 || c.me.up.load(Relaxed) > 0 || !c.me.choked_by.load(Relaxed)
}

impl Conn {
    fn send(&mut self, v: Vec<u8>) {
        self.lost |= self.tx.send(Out::Raw(v)).is_err();
    }

    async fn serve(&mut self, rd: &mut tokio::net::tcp::OwnedReadHalf, ext: bool, mut buf: BytesMut) -> Result<()> {
        let mut haves = self.t.have.subscribe();
        // A assinatura vem antes da foto do que já temos: nenhum aviso se perde.
        let mut mine = Bits::new(self.run.meta.pieces());
        for (i, p) in self.run.swarm.lock().unwrap().state.iter().enumerate() {
            if *p == Piece::Done {
                mine.set(i);
            }
        }
        if ext {
            let port = self.t.shared.port(self.me.engine);
            self.send(wire::ext_handshake(port, Some(self.run.meta.info.len()), self.run.meta.private));
        }
        if mine.count() > 0 {
            self.send(wire::msg(5, mine.bytes()));
        }
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        let (mut ticks, mut last_rx) = (0u32, Instant::now());
        let mut before = (0, 0);
        loop {
            while let Some(m) = wire::parse(&mut buf)? {
                self.on(m)?;
            }
            self.ask();
            ensure!(!self.lost, "escrita encerrada");
            buf.reserve(64 * 1024);
            tokio::select! {
                r = rd.read_buf(&mut buf) => {
                    let n = r?;
                    ensure!(n > 0, "conexão encerrada");
                    last_rx = Instant::now();
                    self.t.shared.down.take(n).await;
                }
                h = haves.recv() => match h {
                    Ok(i) => self.on_consolidated(i),
                    Err(RecvError::Lagged(_)) => {}
                    Err(RecvError::Closed) => bail!("torrent encerrado"),
                },
                _ = tick.tick() => {
                    ticks += 1;
                    let now = (self.me.down.load(Relaxed), self.me.up.load(Relaxed));
                    let ema = |r: &AtomicU64, d: u64| r.store((r.load(Relaxed) * 2 + d) / 3, Relaxed);
                    ema(&self.me.rate_down, now.0 - before.0);
                    ema(&self.me.rate_up, now.1 - before.1);
                    before = now;
                    ensure!(self.me.engine < self.t.active.load(Relaxed), "motor desligado");
                    ensure!(!self.me.replaced.load(Relaxed), "trocado por outro peer");
                    ensure!(last_rx.elapsed() < Duration::from_secs(150), "peer em silêncio");
                    if ticks % 90 == 0 {
                        self.send(vec![0; 4]);
                    }
                    if ticks % 5 == 0 {
                        self.update_interest();
                    }
                    if self.choking == self.me.allow.load(Relaxed) {
                        self.choking = !self.choking;
                        self.round.fetch_add(1, Relaxed);
                        self.send(wire::msg(self.choking as u8 ^ 1, &[]));
                    }
                    if !self.asked.is_empty() && self.last_block.elapsed() > STALLED {
                        bail!("peer parou de enviar");
                    }
                    self.cancel_repeated();
                    let done = self.run.done.load(Relaxed);
                    ensure!(!(done && self.has.all()), "os dois lados já têm tudo");
                }
            }
        }
    }

    fn on(&mut self, m: Msg) -> Result<()> {
        let first = std::mem::take(&mut self.first);
        match m {
            Msg::KeepAlive | Msg::Other => self.first = first,
            Msg::Choke => {
                self.me.choked_by.store(true, Relaxed);
                self.run.swarm.lock().unwrap().release(&self.asked);
                self.asked.clear();
            }
            Msg::Unchoke => {
                self.me.choked_by.store(false, Relaxed);
                self.last_block = Instant::now();
                self.unchoked = Instant::now();
            }
            Msg::Interested => self.me.interested.store(true, Relaxed),
            Msg::NotInterested => self.me.interested.store(false, Relaxed),
            Msg::Have(i) => {
                ensure!((i as usize) < self.run.meta.pieces(), "peça inexistente");
                if self.has.set(i as usize) {
                    let needs = {
                        let mut s = self.run.swarm.lock().unwrap();
                        s.avail[i as usize] = s.avail[i as usize].saturating_add(1);
                        s.needs(i as usize)
                    };
                    self.me.have.store(self.has.count(), Relaxed);
                    if needs {
                        self.set_interest(true);
                    }
                }
            }
            Msg::Bitfield(b) => {
                // Só vale antes de qualquer outra informação de peças.
                ensure!(self.has.count() == 0, "bitfield fora de hora");
                self.has = Bits::from_wire(&b, self.run.meta.pieces())?;
                {
                    let mut s = self.run.swarm.lock().unwrap();
                    for i in 0..self.run.meta.pieces() {
                        if self.has.get(i) {
                            s.avail[i] = s.avail[i].saturating_add(1);
                        }
                    }
                }
                self.me.have.store(self.has.count(), Relaxed);
                self.update_interest();
            }
            Msg::Request(p, begin, len) => {
                let ok = (p as usize) < self.run.meta.pieces()
                    && (1..=128 * 1024).contains(&len)
                    && begin as u64 + len as u64 <= self.run.meta.piece_size(p) as u64;
                ensure!(ok, "pedido inválido");
                let have = self.run.swarm.lock().unwrap().state[p as usize] == Piece::Done;
                if !self.choking && have && self.queued.load(Relaxed) < 500 {
                    self.queued.fetch_add(1, Relaxed);
                    self.lost |= self.blocks.send(Out::Block(p, begin, len, self.round.load(Relaxed))).is_err();
                }
            }
            Msg::Piece(p, begin, data) => {
                let r = Req { piece: p, block: begin / BLOCK };
                // Blocos não pedidos são ignorados.
                if let Some(i) = self.asked.iter().position(|a| *a == r) {
                    let mut s = self.run.swarm.lock().unwrap();
                    ensure!(begin % BLOCK == 0 && data.len() == s.block_len(r) as usize, "bloco com tamanho errado");
                    self.asked.swap_remove(i);
                    if s.got(r) {
                        self.t.engines[self.me.engine].wasted.fetch_add(data.len() as u64, Relaxed);
                    }
                    let staged = s.receive(r, &data, self.me.addr);
                    drop(s);
                    self.last_block = Instant::now();
                    self.me.down.fetch_add(data.len() as u64, Relaxed);
                    self.t.engines[self.me.engine].down.fetch_add(data.len() as u64, Relaxed);
                    if let Some(st) = staged {
                        let _ = self.run.staged.send(st);
                    }
                } else {
                    self.t.engines[self.me.engine].wasted.fetch_add(data.len() as u64, Relaxed);
                }
            }
            Msg::Extended(0, b) => {
                let e = wire::parse_ext_handshake(&b)?;
                self.their_meta = e.ut_metadata;
                if e.reqq > 0 {
                    self.reqq = e.reqq.clamp(8, 1000);
                }
                if let Some(c) = e.client.filter(|c| !c.is_empty()) {
                    *self.me.client.lock().unwrap() = c;
                }
            }
            Msg::Extended(wire::EXT_PEX, b) if !self.run.meta.private => {
                let v = bencode::decode(&b)?;
                let get = |k| v.get(k).and_then(bencode::Value::bytes).unwrap_or(&[]);
                let mut pool = self.t.pool.lock().unwrap();
                pool.add(tracker::compact4(get("added")).take(100));
                pool.add(tracker::compact6(get("added6")).take(100));
            }
            Msg::Extended(wire::EXT_META, b) if self.their_meta != 0 => {
                let v = bencode::decode_prefix(&b)?.0;
                let int = |k| v.get(k).and_then(bencode::Value::int);
                let info = &self.run.meta.info;
                if int("msg_type") == Some(0) && self.queued.load(Relaxed) < 500 {
                    let i = int("piece").unwrap_or(-1);
                    let parts = info.len().div_ceil(BLOCK as usize) as i64;
                    ensure!((0..parts).contains(&i), "parte de metadados inexistente");
                    let start = i as usize * BLOCK as usize;
                    let end = (start + BLOCK as usize).min(info.len());
                    let mut body = format!("d8:msg_typei1e5:piecei{i}e10:total_sizei{}ee", info.len()).into_bytes();
                    body.extend(&info[start..end]);
                    self.send(wire::extended(self.their_meta, &body));
                }
            }
            Msg::Extended(..) => {}
        }
        Ok(())
    }

    fn set_interest(&mut self, on: bool) {
        if self.interested != on {
            self.interested = on;
            self.send(wire::msg(if on { 2 } else { 3 }, &[]));
        }
    }
    fn update_interest(&mut self) {
        let on = {
            let s = self.run.swarm.lock().unwrap();
            (0..s.state.len()).any(|i| self.has.get(i) && s.needs(i))
        };
        self.set_interest(on);
    }

    /// Uma peça entrou no arquivo principal: avisa o peer e desiste de blocos repetidos.
    fn on_consolidated(&mut self, piece: u32) {
        self.send(wire::have(piece));
        let (gone, keep): (Vec<Req>, Vec<Req>) = self.asked.iter().copied().partition(|r| r.piece == piece);
        self.asked = keep;
        for r in gone {
            let len = self.run.swarm.lock().unwrap().block_len(r);
            self.send(wire::cancel(r.piece, r.block * BLOCK, len));
        }
    }

    /// Cancela o que outro peer já entregou, para não receber o mesmo bloco duas vezes.
    fn cancel_repeated(&mut self) {
        let gone: Vec<(Req, u32)> = {
            let s = self.run.swarm.lock().unwrap();
            self.asked.iter().filter(|r| s.got(**r)).map(|r| (*r, s.block_len(*r))).collect()
        };
        self.asked.retain(|a| !gone.iter().any(|(r, _)| r == a));
        for (r, len) in gone {
            self.send(wire::cancel(r.piece, r.block * BLOCK, len));
        }
    }

    /// Mantém pedidos suficientes no ar para cerca de 3 segundos de download.
    fn ask(&mut self) {
        if !self.interested || self.me.choked_by.load(Relaxed) {
            return;
        }
        // Quem se mostrou lento segura poucos blocos, para não prender peças inteiras.
        let floor = if self.unchoked.elapsed() < Duration::from_secs(20) { 24 } else { 8 };
        let depth = (self.me.rate_down.load(Relaxed) as usize * 3 / BLOCK as usize).clamp(floor, self.reqq.max(floor)).min(self.reqq);
        if self.asked.len() > depth * 3 / 4 {
            return;
        }
        // Sem trabalho livre há instantes: não repete a busca a cada pacote recebido.
        if self.nothing.is_some_and(|t| t.elapsed() < Duration::from_millis(200)) {
            return;
        }
        // Rápido é quem passa da média; quem acabou de nos liberar ganha uma chance.
        let fast = self.unchoked.elapsed() < Duration::from_secs(20) || self.me.rate_down.load(Relaxed) >= self.run.average.load(Relaxed);
        let picked: Vec<(Req, u32)> = {
            let mut s = self.run.swarm.lock().unwrap();
            let r = s.pick(self.me.engine, &self.has, depth - self.asked.len(), &self.asked, fast);
            r.into_iter().map(|r| (r, s.block_len(r))).collect()
        };
        self.nothing = picked.is_empty().then(Instant::now);
        self.me.starved.store(picked.is_empty() && self.asked.is_empty(), Relaxed);
        if self.asked.is_empty() && !picked.is_empty() {
            self.last_block = Instant::now();
        }
        for (r, len) in picked {
            self.asked.push(r);
            self.send(wire::request(r.piece, r.block * BLOCK, len));
        }
    }
}
