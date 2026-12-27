//! Decide qual motor baixa qual bloco. Estado puro, sem rede, para ser testável.
use crate::MOTORES;
use crate::meta::Meta;
use crate::wire::{BLOCK, Bits};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Teto de memória para peças em montagem. Centenas de peers com alguns blocos cada
/// já passam de 256 MB; com a área cheia, os rápidos ficam sem ter o que pedir.
const MAX_BUFFERED: usize = 768 << 20;
/// Acumulador: espaço à parte para peças prontas que esperam o disco. Um atraso
/// na gravação enche este espaço, sem tirar trabalho da rede.
const MAX_WAITING: usize = 256 << 20;
/// Um bloco pedido há mais tempo que isto está atrasado e outro peer pode assumi-lo.
const LATE: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize, Default)]
pub enum Mode {
    /// Cada motor recebe um quarto contínuo do que falta.
    #[default]
    Territorios,
    /// Todos atacam primeiro as peças mais raras do enxame.
    Raras,
    /// Do início ao fim, revezando peças: bom para ir abrindo o arquivo.
    Sequencial,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Piece {
    Missing,
    Active,
    /// Baixada, esperando o consolidador.
    Staged,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Req {
    pub piece: u32,
    pub block: u32,
}

struct Active {
    engine: usize,
    buf: Vec<u8>,
    got: Vec<bool>,
    asked: Vec<u8>,
    /// Quando cada bloco foi pedido pela última vez.
    when: Vec<Instant>,
    left: usize,
    from: HashSet<SocketAddr>,
}

/// Peça completa, pronta para o consolidador.
pub struct Staged {
    pub piece: u32,
    pub engine: usize,
    pub data: Vec<u8>,
    pub from: HashSet<SocketAddr>,
}

pub struct Swarm {
    sizes: (usize, usize),
    pub state: Vec<Piece>,
    pub wanted: Vec<bool>,
    pub avail: Vec<u16>,
    /// Motor responsável por cada peça.
    pub territory: Vec<u8>,
    active: BTreeMap<u32, Active>,
    /// Bytes na memória: em montagem mais prontas esperando o disco.
    buffered: usize,
    /// Só a parte em montagem.
    building: usize,
    late: Duration,
    /// Tetos de montagem e de espera pelo disco.
    max: (usize, usize),
    strikes: HashMap<SocketAddr, u32>,
    mode: Mode,
    engines: usize,
    pub assists: [u64; MOTORES],
}

impl Swarm {
    pub fn new(meta: &Meta, done: impl Fn(usize) -> bool, wanted: Vec<bool>, mode: Mode, engines: usize) -> Self {
        let n = meta.pieces();
        let mut s = Self {
            sizes: (meta.piece_len as usize, meta.piece_size(n as u32 - 1)),
            state: (0..n).map(|i| if done(i) { Piece::Done } else { Piece::Missing }).collect(),
            wanted,
            avail: vec![0; n],
            territory: vec![0; n],
            active: BTreeMap::new(),
            buffered: 0,
            building: 0,
            late: LATE,
            max: (MAX_BUFFERED, MAX_WAITING),
            strikes: HashMap::new(),
            mode,
            engines: engines.clamp(1, MOTORES),
            assists: [0; MOTORES],
        };
        s.divide();
        s
    }

    /// Reparte entre os motores somente o que ainda falta depois da validação.
    fn divide(&mut self) {
        let missing: Vec<usize> = (0..self.state.len()).filter(|i| self.needs(*i)).collect();
        for (rank, i) in missing.iter().enumerate() {
            self.territory[*i] = match self.mode {
                Mode::Territorios => rank * self.engines / missing.len(),
                _ => rank % self.engines,
            } as u8;
        }
    }

    pub fn set_engines(&mut self, engines: usize) {
        self.engines = engines.clamp(1, MOTORES);
        self.divide();
    }
    pub fn set_wanted(&mut self, wanted: Vec<bool>) {
        self.wanted = wanted;
        self.divide();
    }
    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.divide();
        }
    }
    pub fn needs(&self, i: usize) -> bool {
        self.wanted[i] && self.state[i] != Piece::Done
    }
    pub fn complete(&self) -> bool {
        (0..self.state.len()).all(|i| !self.needs(i))
    }
    pub fn size(&self, i: usize) -> usize {
        if i + 1 == self.state.len() { self.sizes.1 } else { self.sizes.0 }
    }
    pub fn block_len(&self, r: Req) -> u32 {
        (self.size(r.piece as usize) as u32 - r.block * BLOCK).min(BLOCK)
    }

    /// A área de montagem está cheia.
    fn full(&self) -> bool {
        self.building > 0 && self.building + self.sizes.0 > self.max.0.max(self.sizes.0 * 8)
    }
    /// O disco está tão atrasado que nem o acumulador comporta mais.
    fn disk_behind(&self) -> bool {
        self.buffered - self.building > self.max.1.max(self.sizes.0 * 8)
    }

    fn open(&mut self, engine: usize, has: &Bits, own_only: bool) -> Option<u32> {
        if self.full() || self.disk_behind() {
            return None;
        }
        let n = self.state.len();
        let start = if self.mode == Mode::Sequencial { 0 } else { rand::random_range(0..n) };
        let mut best: Option<(u16, usize)> = None;
        for k in 0..n {
            let i = (start + k) % n;
            if self.state[i] != Piece::Missing || !self.wanted[i] || !has.get(i) {
                continue;
            }
            if own_only && self.mode != Mode::Raras && self.territory[i] as usize != engine {
                continue;
            }
            if self.mode == Mode::Sequencial {
                best = Some((0, i));
                break;
            }
            if best.is_none_or(|b| self.avail[i] < b.0) {
                best = Some((self.avail[i], i));
            }
        }
        let i = best?.1;
        let size = self.size(i);
        let blocks = size.div_ceil(BLOCK as usize);
        self.buffered += size;
        self.building += size;
        self.state[i] = Piece::Active;
        self.active.insert(i as u32, Active {
            engine,
            buf: vec![0; size],
            got: vec![false; blocks],
            asked: vec![0; blocks],
            when: vec![Instant::now(); blocks],
            left: blocks,
            from: HashSet::new(),
        });
        Some(i as u32)
    }

    fn take(&mut self, piece: u32, n: usize, limit: u8, late: Duration, mine: &[Req], out: &mut Vec<Req>) {
        let Some(a) = self.active.get_mut(&piece) else { return };
        for b in 0..a.got.len() {
            if out.len() >= n {
                return;
            }
            let r = Req { piece, block: b as u32 };
            let due = a.asked[b] == 0 || a.when[b].elapsed() >= late;
            if !a.got[b] && a.asked[b] < limit && due && (limit == 1 || !mine.contains(&r)) && !out.contains(&r) {
                a.asked[b] += 1;
                a.when[b] = Instant::now();
                out.push(r);
            }
        }
    }

    /// Escolhe até `n` blocos para um peer do motor `engine`. Com a montagem pela
    /// metade, só peers rápidos (`fast`) abrem peças novas e assumem blocos atrasados;
    /// os lentos ajudam a terminar as que já estão abertas.
    pub fn pick(&mut self, engine: usize, has: &Bits, n: usize, mine: &[Req], fast: bool) -> Vec<Req> {
        let may_open = fast || self.building * 2 < self.max.0;
        let mut out = Vec::new();
        // Primeiro o próprio território; depois ajuda os outros motores.
        for own in [true, false] {
            let before = out.len();
            let open: Vec<u32> =
                self.active.iter().filter(|(p, a)| (a.engine == engine) == own && has.get(**p as usize)).map(|(p, _)| *p).collect();
            for p in open {
                self.take(p, n, 1, Duration::ZERO, mine, &mut out);
            }
            while may_open && out.len() < n {
                let Some(p) = self.open(engine, has, own) else { break };
                self.take(p, n, 1, Duration::ZERO, mine, &mut out);
            }
            if !own {
                self.assists[engine] += (out.len() - before) as u64;
            }
            if out.len() >= n {
                return out;
            }
        }
        // Memória cheia de peças presas em peers lentos: outro peer assume os blocos
        // atrasados, começando pelas peças mais perto de terminar.
        if fast && out.is_empty() && self.full() {
            let mut late: Vec<(usize, u32)> = self.active.iter().filter(|(p, _)| has.get(**p as usize)).map(|(p, a)| (a.left, *p)).collect();
            late.sort_unstable();
            for (_, p) in late {
                self.take(p, n, 2, self.late, mine, &mut out);
                if out.len() >= n {
                    break;
                }
            }
            return out;
        }
        // Reta final: pede os últimos blocos a mais de um peer; o primeiro que chegar vale.
        let missing = (0..self.state.len()).any(|i| self.wanted[i] && self.state[i] == Piece::Missing);
        if out.is_empty() && mine.len() < 8 && !missing {
            let last: Vec<u32> = self.active.keys().copied().filter(|p| has.get(*p as usize)).collect();
            for p in last {
                self.take(p, n.min(8), 3, Duration::ZERO, mine, &mut out);
            }
        }
        out
    }

    /// Bytes em montagem, bytes esperando o disco e se a montagem está cheia.
    pub fn memory(&self) -> (usize, usize, bool) {
        (self.building, self.buffered - self.building, self.full())
    }

    /// O bloco já chegou por outro peer: esperar por ele é desperdício.
    pub fn got(&self, r: Req) -> bool {
        self.active.get(&r.piece).is_none_or(|a| a.got[r.block as usize])
    }

    /// Libera pedidos que não serão atendidos.
    pub fn release(&mut self, reqs: &[Req]) {
        for r in reqs {
            if let Some(a) = self.active.get_mut(&r.piece) {
                let c = &mut a.asked[r.block as usize];
                *c = c.saturating_sub(1);
            }
        }
    }

    /// Recebe um bloco; devolve a peça quando ela fica completa.
    pub fn receive(&mut self, r: Req, data: &[u8], from: SocketAddr) -> Option<Staged> {
        let a = self.active.get_mut(&r.piece)?;
        let b = r.block as usize;
        if a.got[b] {
            return None;
        }
        let start = b * BLOCK as usize;
        a.buf[start..start + data.len()].copy_from_slice(data);
        a.got[b] = true;
        a.left -= 1;
        a.from.insert(from);
        if a.left > 0 {
            return None;
        }
        let a = self.active.remove(&r.piece)?;
        self.building -= a.buf.len();
        self.state[r.piece as usize] = Piece::Staged;
        Some(Staged { piece: r.piece, engine: a.engine, data: a.buf, from: a.from })
    }

    pub fn consolidated(&mut self, s: &Staged) {
        self.buffered -= s.data.len();
        self.state[s.piece as usize] = Piece::Done;
        for a in &s.from {
            self.strikes.remove(a);
        }
    }

    /// Falha ao gravar: a peça volta para a fila sem culpar ninguém.
    pub fn give_back(&mut self, s: &Staged) {
        self.buffered -= s.data.len();
        self.state[s.piece as usize] = Piece::Missing;
    }

    /// Hash não confere: passa a peça a outro motor e devolve quem deve ser banido.
    pub fn reject(&mut self, s: &Staged) -> Vec<SocketAddr> {
        self.give_back(s);
        self.territory[s.piece as usize] = ((s.engine + 1) % self.engines) as u8;
        let mut ban = Vec::new();
        for a in &s.from {
            let n = self.strikes.entry(*a).or_default();
            *n += 1;
            // Único fornecedor é culpado com certeza; em grupo, só com reincidência.
            if s.from.len() == 1 || *n >= 3 {
                ban.push(*a);
            }
        }
        ban
    }

    pub fn progress(&self, piece: u32) -> f32 {
        self.active.get(&piece).map_or(0.0, |a| 1.0 - a.left as f32 / a.got.len() as f32)
    }
    pub fn active(&self) -> impl Iterator<Item = (u32, usize)> + '_ {
        self.active.iter().map(|(p, a)| (*p, a.engine))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(pieces: usize) -> Meta {
        let len = pieces * 32768 - 100;
        let mut info = format!("d6:lengthi{len}e4:name1:x12:piece lengthi32768e6:pieces{}:", pieces * 20).into_bytes();
        info.extend(vec![0u8; pieces * 20]);
        info.push(b'e');
        Meta::from_info(&info).unwrap()
    }
    fn full(n: usize) -> Bits {
        let mut b = Bits::new(n);
        (0..n).for_each(|i| {
            b.set(i);
        });
        b
    }

    #[test]
    fn divide_so_o_que_falta() {
        // As 8 primeiras já foram validadas: sobram 16, quatro para cada motor.
        let s = Swarm::new(&meta(24), |i| i < 8, vec![true; 24], Mode::Territorios, 4);
        for e in 0..4u8 {
            let mine: Vec<usize> = (8..24).filter(|i| s.territory[*i] == e).collect();
            assert_eq!(mine, (8 + e as usize * 4..12 + e as usize * 4).collect::<Vec<_>>());
        }
    }

    #[test]
    fn nenhum_bloco_repetido_antes_da_reta_final() {
        let mut s = Swarm::new(&meta(16), |_| false, vec![true; 16], Mode::Territorios, 4);
        let mut all: Vec<Req> = Vec::new();
        for e in 0..4 {
            let got = s.pick(e, &full(16), 8, &[], true);
            assert!(got.iter().all(|r| r.piece as usize / 4 == e));
            all.extend(got);
        }
        assert_eq!(all.len(), 32);
        let uniq: HashSet<_> = all.iter().map(|r| (r.piece, r.block)).collect();
        assert_eq!(uniq.len(), 32);
        assert_eq!(s.pick(0, &full(16), 4, &[], true).len(), 4, "reta final deve duplicar");
    }

    #[test]
    fn motor_livre_ajuda_os_outros() {
        let mut s = Swarm::new(&meta(8), |_| false, vec![true; 8], Mode::Territorios, 4);
        assert_eq!(s.pick(0, &full(8), 16, &[], true).len(), 16);
        assert_eq!(s.assists[0], 12);
    }

    #[test]
    fn peca_corrompida_muda_de_motor_e_bane() {
        let mut s = Swarm::new(&meta(4), |_| false, vec![true; 4], Mode::Territorios, 4);
        let who = "1.2.3.4:5".parse().unwrap();
        let mut staged = None;
        for r in s.pick(1, &full(4), 2, &[], true) {
            let len = s.block_len(r) as usize;
            staged = s.receive(r, &vec![0; len], who).or(staged);
        }
        let st = staged.unwrap();
        assert_eq!(s.reject(&st), vec![who]);
        assert_eq!((s.state[1], s.territory[1], s.buffered), (Piece::Missing, 2, 0));
    }

    #[test]
    fn peers_lentos_nao_deixam_os_rapidos_sem_trabalho() {
        let n = 1000;
        let mut s = Swarm::new(&meta(n), |_| false, vec![true; n], Mode::Territorios, 4);
        s.max = (16 << 20, 16 << 20);
        // Peers lentos ocupam toda a memória com pedidos que não chegam.
        let slow = s.pick(0, &full(n), n * 2, &[], true);
        assert!(s.full());
        assert!(s.pick(1, &full(n), 32, &[], true).is_empty(), "bloco recém-pedido ainda não está atrasado");
        s.late = Duration::ZERO;
        let fast = s.pick(1, &full(n), 32, &[], true);
        assert_eq!(fast.len(), 32, "o peer rápido deveria assumir blocos atrasados");
        assert!(fast.iter().all(|r| slow.contains(r)));
        assert!(s.pick(0, &full(n), 32, &slow, true).is_empty(), "ninguém pede duas vezes o mesmo bloco");
        let r = fast[0];
        assert!(!s.got(r));
        s.receive(r, &vec![0; s.block_len(r) as usize], "1.2.3.4:5".parse().unwrap());
        assert!(s.got(r), "o peer lento deve saber que pode cancelar");
    }

    #[test]
    fn com_memoria_apertada_o_rapido_tem_prioridade() {
        let n = 1000;
        let mut s = Swarm::new(&meta(n), |_| false, vec![true; n], Mode::Territorios, 4);
        s.max = (16 << 20, 16 << 20);
        assert_eq!(s.pick(0, &full(n), 8, &[], false).len(), 8, "com folga, o lento também abre peças");
        s.pick(0, &full(n), 600, &[], true);
        assert!(!s.full());
        assert!(s.pick(1, &full(n), 8, &[], false).is_empty(), "o espaço que resta é dos rápidos");
        assert_eq!(s.pick(1, &full(n), 8, &[], true).len(), 8);
    }

    #[test]
    fn disco_atrasado_vai_para_o_acumulador() {
        let n = 2000;
        let mut s = Swarm::new(&meta(n), |_| false, vec![true; n], Mode::Territorios, 4);
        s.max = (16 << 20, 16 << 20);
        let who = "1.2.3.4:5".parse().unwrap();
        let mut waiting = Vec::new();
        // Tudo que chega fica esperando o disco, que não grava nada.
        loop {
            let got = s.pick(0, &full(n), 512, &[], true);
            if got.is_empty() {
                break;
            }
            for r in got {
                let len = s.block_len(r) as usize;
                waiting.extend(s.receive(r, &vec![0; len], who));
            }
        }
        let bytes: usize = waiting.iter().map(|w| w.data.len()).sum();
        assert!((s.max.1..s.max.1 + (17 << 20)).contains(&bytes), "acumulou {bytes}");
        // Assim que o disco grava, a rede volta a ter trabalho.
        waiting.drain(..8).for_each(|w| s.consolidated(&w));
        while s.disk_behind() {
            s.consolidated(&waiting.pop().unwrap());
        }
        assert_eq!(s.pick(0, &full(n), 32, &[], true).len(), 32);
    }

    #[test]
    fn ignora_arquivos_nao_escolhidos() {
        let mut w = vec![true; 8];
        w[3] = false;
        let mut s = Swarm::new(&meta(8), |_| false, w, Mode::Sequencial, 4);
        assert!(s.pick(0, &full(8), 99, &[], true).iter().all(|r| r.piece != 3));
    }
}
