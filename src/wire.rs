//! Protocolo entre peers (BEP 3, 9, 10, 11).
use crate::bencode::{self, Value};
use crate::meta::Hash;
use anyhow::{Result, ensure};
use bytes::{Buf, Bytes, BytesMut};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub const BLOCK: u32 = 16 * 1024;
/// Ids que nós atribuímos às extensões (o outro lado usa estes para falar conosco).
pub const EXT_PEX: u8 = 1;
pub const EXT_META: u8 = 2;

#[derive(Debug)]
pub enum Msg {
    KeepAlive,
    Choke,
    Unchoke,
    Interested,
    NotInterested,
    Have(u32),
    Bitfield(Bytes),
    Request(u32, u32, u32),
    Piece(u32, u32, Bytes),
    Extended(u8, Bytes),
    Other,
}

/// Retira a próxima mensagem completa do buffer, se houver.
pub fn parse(buf: &mut BytesMut) -> Result<Option<Msg>> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes(buf[..4].try_into().unwrap()) as usize;
    ensure!(len <= 2 << 20, "mensagem grande demais");
    if buf.len() < 4 + len {
        return Ok(None);
    }
    buf.advance(4);
    if len == 0 {
        return Ok(Some(Msg::KeepAlive));
    }
    let mut b = buf.split_to(len).freeze();
    let id = b.get_u8();
    let need = match id {
        4 => 4,
        6 => 12,
        7 => 8,
        20 => 1,
        _ => 0,
    };
    ensure!(b.len() >= need, "mensagem truncada");
    Ok(Some(match id {
        0 => Msg::Choke,
        1 => Msg::Unchoke,
        2 => Msg::Interested,
        3 => Msg::NotInterested,
        4 => Msg::Have(b.get_u32()),
        5 => Msg::Bitfield(b),
        6 => Msg::Request(b.get_u32(), b.get_u32(), b.get_u32()),
        7 => Msg::Piece(b.get_u32(), b.get_u32(), b),
        20 => Msg::Extended(b.get_u8(), b),
        _ => Msg::Other,
    }))
}

pub fn msg(id: u8, body: &[u8]) -> Vec<u8> {
    let mut v = (body.len() as u32 + 1).to_be_bytes().to_vec();
    v.push(id);
    v.extend_from_slice(body);
    v
}
pub fn have(i: u32) -> Vec<u8> {
    msg(4, &i.to_be_bytes())
}
fn triple(id: u8, a: u32, b: u32, c: u32) -> Vec<u8> {
    let mut v = [0; 12];
    v[..4].copy_from_slice(&a.to_be_bytes());
    v[4..8].copy_from_slice(&b.to_be_bytes());
    v[8..].copy_from_slice(&c.to_be_bytes());
    msg(id, &v)
}
pub fn request(piece: u32, begin: u32, len: u32) -> Vec<u8> {
    triple(6, piece, begin, len)
}
pub fn cancel(piece: u32, begin: u32, len: u32) -> Vec<u8> {
    triple(8, piece, begin, len)
}
pub fn piece(piece: u32, begin: u32, data: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(13 + data.len());
    v.extend((data.len() as u32 + 9).to_be_bytes());
    v.push(7);
    v.extend(piece.to_be_bytes());
    v.extend(begin.to_be_bytes());
    v.extend_from_slice(data);
    v
}
pub fn extended(id: u8, body: &[u8]) -> Vec<u8> {
    msg(20, &[&[id], body].concat())
}
pub fn ext_handshake(port: u16, meta_size: Option<usize>, private: bool) -> Vec<u8> {
    let pex = if private { String::new() } else { format!("6:ut_pexi{EXT_PEX}e") };
    let size = meta_size.map(|n| format!("13:metadata_sizei{n}e")).unwrap_or_default();
    let v = format!("Quadra {}", env!("CARGO_PKG_VERSION"));
    let d = format!("d1:md11:ut_metadatai{EXT_META}e{pex}e{size}1:pi{port}e4:reqqi250e1:v{}:{v}e", v.len());
    extended(0, d.as_bytes())
}

#[derive(Default, Debug)]
pub struct ExtInfo {
    pub ut_metadata: u8,
    pub metadata_size: usize,
    pub reqq: usize,
    pub client: Option<String>,
}
pub fn parse_ext_handshake(b: &[u8]) -> Result<ExtInfo> {
    let v = bencode::decode(b)?;
    let int = |k| v.get(k).and_then(Value::int).unwrap_or(0).max(0) as usize;
    Ok(ExtInfo {
        ut_metadata: v.get("m").and_then(|m| m.get("ut_metadata")).and_then(Value::int).unwrap_or(0) as u8,
        metadata_size: int("metadata_size"),
        reqq: int("reqq"),
        client: v.get("v").and_then(Value::text).map(|s| s.chars().filter(|c| !c.is_control()).take(40).collect()),
    })
}

pub struct Handshake {
    pub hash: Hash,
    pub peer_id: Hash,
    pub extended: bool,
}

pub fn handshake(hash: &Hash, peer_id: &Hash) -> Vec<u8> {
    let mut v = b"\x13BitTorrent protocol\0\0\0\0\0\x10\0\0".to_vec();
    v.extend(hash);
    v.extend(peer_id);
    v
}

pub async fn read_handshake(s: &mut TcpStream) -> Result<Handshake> {
    let mut b = [0u8; 68];
    timeout(Duration::from_secs(10), s.read_exact(&mut b)).await??;
    ensure!(&b[..20] == b"\x13BitTorrent protocol", "protocolo desconhecido");
    Ok(Handshake {
        hash: b[28..48].try_into().unwrap(),
        peer_id: b[48..].try_into().unwrap(),
        extended: b[25] & 0x10 != 0,
    })
}

pub async fn connect(addr: SocketAddr, hash: &Hash, peer_id: &Hash) -> Result<(TcpStream, Handshake)> {
    let mut s = timeout(Duration::from_secs(8), TcpStream::connect(addr)).await??;
    s.set_nodelay(true)?;
    s.write_all(&handshake(hash, peer_id)).await?;
    let h = read_handshake(&mut s).await?;
    ensure!(h.hash == *hash, "peer respondeu por outro torrent");
    Ok((s, h))
}

/// Baixa os metadados de um magnet a partir de um único peer.
pub async fn fetch_metadata(addr: SocketAddr, hash: &Hash, peer_id: &Hash, port: u16) -> Result<Vec<u8>> {
    let (mut s, h) = connect(addr, hash, peer_id).await?;
    ensure!(h.extended, "peer sem suporte a metadados");
    Ok(receive_metadata(&mut s, hash, port).await?.0)
}

/// Pede os metadados em uma conexão já apresentada. Devolve também o que o peer disse
/// nesse meio-tempo (peças que tem, por exemplo), para a conexão seguir em uso.
pub async fn receive_metadata(s: &mut TcpStream, hash: &Hash, port: u16) -> Result<(Vec<u8>, BytesMut)> {
    s.write_all(&ext_handshake(port, None, false)).await?;
    let mut buf = BytesMut::new();
    let mut early = BytesMut::new();
    let mut out: Vec<u8> = Vec::new();
    let mut got: Vec<bool> = Vec::new();
    timeout(Duration::from_secs(40), async {
        loop {
            loop {
                let size = buf.first_chunk::<4>().map_or(0, |n| 4 + u32::from_be_bytes(*n) as usize);
                let raw = buf.get(..size).map(<[u8]>::to_vec).unwrap_or_default();
                let Some(m) = parse(&mut buf)? else { break };
                if !matches!(m, Msg::Extended(EXT_META, _)) {
                    ensure!(early.len() + raw.len() <= 4 << 20, "peer enviou demais antes dos metadados");
                    early.extend_from_slice(&raw);
                }
                match m {
                    Msg::Extended(0, b) if got.is_empty() => {
                        let e = parse_ext_handshake(&b)?;
                        ensure!(e.ut_metadata != 0, "peer sem metadados");
                        ensure!((1..=32 << 20).contains(&e.metadata_size), "tamanho de metadados inválido");
                        out = vec![0; e.metadata_size];
                        got = vec![false; e.metadata_size.div_ceil(BLOCK as usize)];
                        for i in 0..got.len() {
                            let r = format!("d8:msg_typei0e5:piecei{i}ee");
                            s.write_all(&extended(e.ut_metadata, r.as_bytes())).await?;
                        }
                    }
                    Msg::Extended(EXT_META, b) => {
                        let (v, used) = bencode::decode_prefix(&b)?;
                        let kind = v.get("msg_type").and_then(Value::int);
                        if kind == Some(0) {
                            continue;
                        }
                        ensure!(kind == Some(1), "peer recusou os metadados");
                        let i = v.get("piece").and_then(Value::int).unwrap_or(-1) as usize;
                        ensure!(i < got.len(), "parte inválida");
                        let start = i * BLOCK as usize;
                        let end = (start + BLOCK as usize).min(out.len());
                        ensure!(b.len() - used == end - start, "parte com tamanho errado");
                        out[start..end].copy_from_slice(&b[used..]);
                        got[i] = true;
                        if got.iter().all(|g| *g) {
                            ensure!(crate::meta::sha1(&out) == *hash, "metadados corrompidos");
                            return Ok(());
                        }
                    }
                    _ => {}
                }
            }
            ensure!(s.read_buf(&mut buf).await? > 0, "conexão encerrada");
        }
    })
    .await??;
    early.extend_from_slice(&buf);
    Ok((out, early))
}

/// Nome do cliente a partir do peer-id no estilo Azureus (`-qB5000-`).
pub fn client_name(id: &Hash) -> String {
    if id[0] != b'-' || id[7] != b'-' {
        return "desconhecido".into();
    }
    let name = match &id[1..3] {
        b"qB" => "qBittorrent",
        b"TR" => "Transmission",
        b"UT" => "µTorrent",
        b"DE" => "Deluge",
        b"LT" | b"lt" => "libtorrent",
        b"BC" => "BitComet",
        b"BI" => "BiglyBT",
        b"QD" => "Quadra",
        _ => return String::from_utf8_lossy(&id[1..7]).chars().filter(|c| !c.is_control()).collect(),
    };
    let ver: Vec<String> = id[3..6].iter().map(|c| (*c as char).to_string()).collect();
    format!("{name} {}", ver.join("."))
}

/// Conjunto de peças que um peer possui.
#[derive(Clone)]
pub struct Bits {
    v: Vec<u8>,
    len: usize,
    count: usize,
}
impl Bits {
    pub fn new(len: usize) -> Self {
        Self { v: vec![0; len.div_ceil(8)], len, count: 0 }
    }
    pub fn from_wire(b: &[u8], len: usize) -> Result<Self> {
        ensure!(b.len() == len.div_ceil(8), "bitfield com tamanho errado");
        let mut s = Self { v: b.to_vec(), len, count: 0 };
        s.count = (0..len).filter(|i| s.get(*i)).count();
        Ok(s)
    }
    pub fn get(&self, i: usize) -> bool {
        i < self.len && self.v[i / 8] & (0x80 >> (i % 8)) != 0
    }
    pub fn set(&mut self, i: usize) -> bool {
        if i >= self.len || self.get(i) {
            return false;
        }
        self.v[i / 8] |= 0x80 >> (i % 8);
        self.count += 1;
        true
    }
    pub fn count(&self) -> usize {
        self.count
    }
    pub fn all(&self) -> bool {
        self.count == self.len
    }
    pub fn bytes(&self) -> &[u8] {
        &self.v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mensagens_fragmentadas_e_invalidas() {
        let full = piece(3, 16384, b"dados");
        let mut buf = BytesMut::from(&full[..7]);
        assert!(parse(&mut buf).unwrap().is_none());
        buf.extend_from_slice(&full[7..]);
        assert!(matches!(parse(&mut buf).unwrap(), Some(Msg::Piece(3, 16384, d)) if &d[..] == b"dados"));
        assert!(parse(&mut BytesMut::from(&[255u8; 8][..])).is_err());
        assert!(parse(&mut BytesMut::from(&[0, 0, 0, 2, 4, 0][..])).is_err());
    }
    #[test]
    fn handshake_de_extensao_e_bencode_valido() {
        let m = ext_handshake(6881, Some(10), false);
        let e = parse_ext_handshake(&m[6..]).unwrap();
        assert_eq!((e.ut_metadata, e.metadata_size, e.reqq), (EXT_META, 10, 250));
        assert!(e.client.unwrap().starts_with("Quadra"));
    }
}
