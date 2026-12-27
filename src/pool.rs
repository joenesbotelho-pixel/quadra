//! Endereços de peers conhecidos, repartidos entre os motores.
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

const MAX_KNOWN: usize = 4000;

struct Known {
    /// Um bit por motor conectado (ou conectando) a este endereço.
    in_use: u8,
    /// Motores cuja conexão repetida foi recusada pelo peer.
    refused: u8,
    fails: u32,
    next_try: Instant,
}

#[derive(Default)]
pub struct Pool {
    known: HashMap<SocketAddr, Known>,
    banned: HashSet<String>,
}

/// Bane por IP; em loopback, por endereço completo.
fn ban_key(a: &SocketAddr) -> String {
    if a.ip().is_loopback() { a.to_string() } else { a.ip().to_canonical().to_string() }
}

impl Pool {
    pub fn add(&mut self, addrs: impl IntoIterator<Item = SocketAddr>) {
        for a in addrs {
            if a.port() == 0 || a.ip().is_unspecified() || a.ip().is_multicast() || self.is_banned(&a) {
                continue;
            }
            if self.known.len() >= MAX_KNOWN {
                break;
            }
            self.known.entry(a).or_insert(Known { in_use: 0, refused: 0, fails: 0, next_try: Instant::now() });
        }
    }

    /// Escolhe um endereço para o motor. Prefere quem ninguém está usando; se não
    /// houver e `share` permitir, abre uma conexão extra com um peer de outro motor.
    pub fn lease(&mut self, engine: usize, share: bool) -> Option<SocketAddr> {
        let now = Instant::now();
        let bit = 1u8 << engine;
        let ready = |k: &&mut Known| k.next_try <= now;
        let free = self.known.iter_mut().filter(|(_, k)| k.in_use == 0 && ready(k)).min_by_key(|(_, k)| k.fails);
        let pick = match free {
            Some(f) => Some(f),
            None if share => self
                .known
                .iter_mut()
                .filter(|(_, k)| k.in_use != 0 && (k.in_use | k.refused) & bit == 0 && ready(k))
                .min_by_key(|(_, k)| k.in_use.count_ones()),
            None => None,
        };
        pick.map(|(a, k)| {
            k.in_use |= bit;
            *a
        })
    }

    /// Quantos endereços livres ainda não decepcionaram.
    pub fn fresh(&self) -> usize {
        let now = Instant::now();
        self.known.values().filter(|k| k.in_use == 0 && k.fails == 0 && k.next_try <= now).count()
    }

    /// Devolve o endereço. `useful` indica que a conexão chegou a trabalhar.
    pub fn release(&mut self, a: &SocketAddr, engine: usize, useful: bool) {
        let Some(k) = self.known.get_mut(a) else { return };
        let bit = 1u8 << engine;
        k.in_use &= !bit;
        if useful {
            k.fails = 0;
            k.next_try = Instant::now() + Duration::from_secs(20);
        } else if k.in_use != 0 {
            k.refused |= bit;
        } else {
            k.fails += 1;
            k.next_try = Instant::now() + Duration::from_secs(20 << k.fails.min(5));
            if k.fails > 5 {
                self.known.remove(a);
            }
        }
    }

    pub fn ban(&mut self, a: &SocketAddr) {
        let key = ban_key(a);
        self.known.retain(|k, _| ban_key(k) != key);
        self.banned.insert(key);
    }
    pub fn is_banned(&self, a: &SocketAddr) -> bool {
        self.banned.contains(&ban_key(a))
    }
    pub fn len(&self) -> usize {
        self.known.len()
    }
    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }
    /// Esquece conexões de uma execução anterior.
    pub fn reset(&mut self) {
        for k in self.known.values_mut() {
            k.in_use = 0;
            k.refused = 0;
            k.next_try = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reparte_antes_de_repetir() {
        let mut p = Pool::default();
        p.add(["10.0.0.1:1".parse().unwrap(), "10.0.0.2:1".parse().unwrap()]);
        let (a, b) = (p.lease(0, true).unwrap(), p.lease(1, true).unwrap());
        assert_ne!(a, b);
        assert!(p.lease(2, false).is_none());
        let c = p.lease(2, true).unwrap();
        p.release(&c, 2, false); // peer recusou a segunda conexão
        assert_ne!(p.lease(2, true), Some(c));
        p.ban(&a);
        p.add([a]);
        assert_eq!(p.len(), 1);
    }
}
