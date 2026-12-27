//! Anúncio em trackers HTTP(S) e UDP (BEP 3, 7, 15, 23).
use crate::bencode::{self, Value};
use crate::meta::Hash;
use anyhow::{Context, Result, bail, ensure};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::time::timeout;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Event {
    None,
    Completed,
    Started,
    Stopped,
}

pub struct Announce {
    pub hash: Hash,
    pub peer_id: Hash,
    pub port: u16,
    pub uploaded: u64,
    pub downloaded: u64,
    pub left: u64,
    pub event: Event,
}

#[derive(Debug, Default)]
pub struct Reply {
    pub interval: u64,
    pub seeds: u32,
    pub leechers: u32,
    pub peers: Vec<SocketAddr>,
}

pub async fn announce(http: &reqwest::Client, url: &str, a: &Announce) -> Result<Reply> {
    if url.starts_with("udp://") {
        udp(url, a).await
    } else if url.starts_with("http://") || url.starts_with("https://") {
        http_announce(http, url, a).await
    } else {
        bail!("tipo de tracker não suportado")
    }
}

async fn http_announce(http: &reqwest::Client, url: &str, a: &Announce) -> Result<Reply> {
    let esc = |h: &[u8]| h.iter().map(|b| format!("%{b:02X}")).collect::<String>();
    let sep = if url.contains('?') { '&' } else { '?' };
    let event = match a.event {
        Event::None => "",
        Event::Completed => "&event=completed",
        Event::Started => "&event=started",
        Event::Stopped => "&event=stopped",
    };
    let full = format!(
        "{url}{sep}info_hash={}&peer_id={}&port={}&uploaded={}&downloaded={}&left={}&compact=1&numwant=200{event}",
        esc(&a.hash), esc(&a.peer_id), a.port, a.uploaded, a.downloaded, a.left
    );
    let mut res = http.get(full).timeout(Duration::from_secs(20)).send().await.map_err(|e| e.without_url())?;
    let status = res.status();
    let mut body = Vec::new();
    while let Some(c) = res.chunk().await? {
        body.extend_from_slice(&c);
        ensure!(body.len() < 4 << 20, "resposta grande demais");
    }
    parse_http(&body).with_context(|| format!("HTTP {status}"))
}

fn parse_http(body: &[u8]) -> Result<Reply> {
    let v = bencode::decode(body)?;
    if let Some(f) = v.get("failure reason").and_then(Value::text) {
        bail!("{f}");
    }
    let num = |k| v.get(k).and_then(Value::int).unwrap_or(0).max(0);
    let mut peers = Vec::new();
    match v.get("peers") {
        Some(Value::Bytes(b)) => peers.extend(compact4(b)),
        Some(Value::List(l)) => {
            for p in l {
                let ip = p.get("ip").and_then(Value::text).and_then(|s| s.parse().ok());
                let port = p.get("port").and_then(Value::int).and_then(|p| u16::try_from(p).ok());
                if let (Some(ip), Some(port)) = (ip, port) {
                    peers.push(SocketAddr::new(ip, port));
                }
            }
        }
        _ => {}
    }
    if let Some(b) = v.get("peers6").and_then(Value::bytes) {
        peers.extend(compact6(b));
    }
    Ok(Reply { interval: num("interval") as u64, seeds: num("complete") as u32, leechers: num("incomplete") as u32, peers })
}

pub fn compact4(b: &[u8]) -> impl Iterator<Item = SocketAddr> + '_ {
    b.chunks_exact(6).map(|c| (Ipv4Addr::new(c[0], c[1], c[2], c[3]), u16::from_be_bytes([c[4], c[5]])).into())
}
pub fn compact6(b: &[u8]) -> impl Iterator<Item = SocketAddr> + '_ {
    b.chunks_exact(18).map(|c| {
        let ip: [u8; 16] = c[..16].try_into().unwrap();
        (Ipv6Addr::from(ip), u16::from_be_bytes([c[16], c[17]])).into()
    })
}

async fn udp(url: &str, a: &Announce) -> Result<Reply> {
    let host = url[6..].split('/').next().unwrap_or_default();
    let addr = tokio::net::lookup_host(host).await?.next().context("tracker não encontrado")?;
    let sock = UdpSocket::bind(if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" }).await?;
    sock.connect(addr).await?;

    let mut req = 0x41727101980u64.to_be_bytes().to_vec();
    req.extend(0u32.to_be_bytes());
    let r = exchange(&sock, req, 0).await?;
    ensure!(r.len() >= 16, "resposta curta");

    let mut req = r[8..16].to_vec();
    req.extend(1u32.to_be_bytes());
    let mut tail = Vec::new();
    tail.extend(a.hash);
    tail.extend(a.peer_id);
    for n in [a.downloaded, a.left, a.uploaded] {
        tail.extend(n.to_be_bytes());
    }
    tail.extend((a.event as u32).to_be_bytes());
    tail.extend(0u32.to_be_bytes());
    tail.extend(u32::from_be_bytes(a.peer_id[16..].try_into().unwrap()).to_be_bytes());
    tail.extend(200u32.to_be_bytes());
    tail.extend(a.port.to_be_bytes());
    req.extend(tail);
    let r = exchange(&sock, req, 1).await?;
    ensure!(r.len() >= 20, "resposta curta");
    let n = |i: usize| u32::from_be_bytes(r[i..i + 4].try_into().unwrap());
    let peers = if addr.is_ipv4() { compact4(&r[20..]).collect() } else { compact6(&r[20..]).collect() };
    Ok(Reply { interval: n(8) as u64, leechers: n(12), seeds: n(16), peers })
}

/// Envia com novas tentativas. O id da transação entra logo após os 12 primeiros bytes.
async fn exchange(sock: &UdpSocket, mut req: Vec<u8>, action: u32) -> Result<Vec<u8>> {
    let tid: [u8; 4] = rand::random();
    req.splice(12..12, tid);
    let mut buf = vec![0; 8192];
    for wait in [4, 8] {
        sock.send(&req).await?;
        let got = timeout(Duration::from_secs(wait), async {
            loop {
                let n = sock.recv(&mut buf).await?;
                if n >= 8 && buf[4..8] == tid {
                    return Ok::<_, std::io::Error>(n);
                }
            }
        })
        .await;
        if let Ok(n) = got {
            let r = &buf[..n?];
            let kind = u32::from_be_bytes(r[..4].try_into().unwrap());
            if kind == 3 {
                bail!("{}", String::from_utf8_lossy(&r[8..]));
            }
            ensure!(kind == action, "resposta inesperada");
            return Ok(r.to_vec());
        }
    }
    bail!("o tracker não respondeu")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resposta_http() {
        let r = parse_http(b"d8:completei3e10:incompletei1e8:intervali900e5:peers6:\x7f\0\0\x01\x1a\xe1e").unwrap();
        assert_eq!((r.seeds, r.interval, r.peers[0].to_string()), (3, 900, "127.0.0.1:6881".into()));
        assert_eq!(parse_http(b"d14:failure reason4:nadae").unwrap_err().to_string(), "nada");
    }
}
