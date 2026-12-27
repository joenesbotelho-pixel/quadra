//! Metadados: arquivos .torrent e links magnet.
use crate::bencode::{self, Value};
use anyhow::{Context, Result, bail, ensure};
use sha1::{Digest, Sha1};
use std::collections::HashSet;
use std::path::PathBuf;

pub type Hash = [u8; 20];

pub fn sha1(data: &[u8]) -> Hash {
    Sha1::digest(data).into()
}

pub fn hex(data: &[u8]) -> String {
    data.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub offset: u64,
    pub len: u64,
    /// Arquivo de preenchimento (BEP 47): só zeros, nunca vai para o disco.
    pub pad: bool,
}

#[derive(Debug, Clone)]
pub struct Meta {
    pub info_hash: Hash,
    pub info: Vec<u8>,
    pub name: String,
    pub piece_len: u32,
    pub hashes: Vec<Hash>,
    pub files: Vec<FileEntry>,
    pub total: u64,
    pub private: bool,
}

impl Meta {
    pub fn from_info(info: &[u8]) -> Result<Meta> {
        let v = bencode::decode(info)?;
        let hashes: Vec<Hash> = match v.get("pieces").and_then(Value::bytes) {
            Some(p) => {
                ensure!(p.len() % 20 == 0, "lista de hashes inválida");
                p.chunks_exact(20).map(|c| c.try_into().unwrap()).collect()
            }
            None => bail!("torrent apenas BitTorrent v2 ainda não é suportado"),
        };
        let piece_len = v.get("piece length").and_then(Value::int).context("sem tamanho de peça")?;
        ensure!((1024..=256 << 20).contains(&piece_len), "tamanho de peça inválido");
        let raw_name = v.get("name.utf-8").or(v.get("name")).and_then(Value::text).unwrap_or_default();
        let name = safe_component(&raw_name);

        let mut files = Vec::new();
        let mut total = 0u64;
        let mut seen = HashSet::new();
        if let Some(list) = v.get("files") {
            for f in list.list() {
                let len = f.get("length").and_then(Value::int).context("arquivo sem tamanho")?;
                ensure!(len >= 0, "tamanho negativo");
                let mut path = PathBuf::from(&name);
                let parts = f.get("path.utf-8").or(f.get("path")).context("arquivo sem caminho")?;
                ensure!(!parts.list().is_empty(), "arquivo sem caminho");
                for c in parts.list() {
                    path.push(safe_component(&c.text().context("caminho inválido")?));
                }
                let pad = f.get("attr").and_then(Value::bytes).is_some_and(|a| a.contains(&b'p'));
                // Dois nomes podem ficar iguais depois da limpeza (ou no Windows,
                // que ignora maiúsculas): nunca deixamos um sobrescrever o outro.
                let base = path.clone();
                let mut n = 1;
                while !pad && !seen.insert(path.to_string_lossy().to_lowercase()) {
                    let ext = base.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
                    let stem = base.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    path = base.with_file_name(format!("{stem} ({n}){ext}"));
                    n += 1;
                }
                files.push(FileEntry { path, offset: total, len: len as u64, pad });
                total = total.checked_add(len as u64).context("torrent grande demais")?;
            }
        } else {
            let len = v.get("length").and_then(Value::int).context("sem tamanho")?;
            ensure!(len >= 0, "tamanho negativo");
            total = len as u64;
            files.push(FileEntry { path: name.clone().into(), offset: 0, len: total, pad: false });
        }
        ensure!(total > 0, "torrent vazio");
        ensure!(total.div_ceil(piece_len as u64) == hashes.len() as u64, "quantidade de peças não confere");
        Ok(Meta {
            info_hash: sha1(info),
            info: info.to_vec(),
            name,
            piece_len: piece_len as u32,
            hashes,
            files,
            total,
            private: v.get("private").and_then(Value::int) == Some(1),
        })
    }

    pub fn pieces(&self) -> usize {
        self.hashes.len()
    }
    pub fn piece_size(&self, i: u32) -> usize {
        let start = i as u64 * self.piece_len as u64;
        (self.total - start).min(self.piece_len as u64) as usize
    }
    /// Peças tocadas pelo arquivo.
    pub fn file_pieces(&self, f: &FileEntry) -> std::ops::Range<usize> {
        if f.len == 0 {
            return 0..0;
        }
        let pl = self.piece_len as u64;
        (f.offset / pl) as usize..((f.offset + f.len - 1) / pl) as usize + 1
    }
}

/// Transforma um componente de caminho vindo da rede em um nome inofensivo.
fn safe_component(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_control() || "<>:\"/\\|?*".contains(c) { '_' } else { c })
        .take(200)
        .collect();
    out.truncate(out.trim_end_matches(['.', ' ']).len());
    let stem = out.split('.').next().unwrap_or("").trim().to_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.chars().count() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.ends_with(|c: char| c.is_numeric()));
    if device || out.is_empty() {
        out.insert(0, '_');
    }
    out
}

/// O que o usuário adicionou, antes de virar um torrent ativo.
#[derive(Debug, Clone)]
pub struct Source {
    pub info_hash: Hash,
    pub name: String,
    pub trackers: Vec<String>,
    pub peers: Vec<std::net::SocketAddr>,
    pub meta: Option<Meta>,
}

impl Source {
    pub fn from_torrent(data: &[u8]) -> Result<Source> {
        let v = bencode::decode(data).context("este arquivo não é um .torrent válido")?;
        let info = v.entry("info").context("este arquivo não é um .torrent válido")?.raw;
        let meta = Meta::from_info(info)?;
        let mut trackers: Vec<String> = Vec::new();
        let tiers = v.get("announce-list").map(Value::list).unwrap_or(&[]);
        for t in tiers.iter().flat_map(Value::list).chain(v.get("announce")).filter_map(Value::text) {
            if !t.is_empty() && !trackers.contains(&t) {
                trackers.push(t);
            }
        }
        Ok(Source { info_hash: meta.info_hash, name: meta.name.clone(), trackers, peers: vec![], meta: Some(meta) })
    }

    /// A partir do dicionário `info` já codificado.
    pub fn from_info(info: &[u8], trackers: Vec<String>) -> Result<Source> {
        let meta = Meta::from_info(info)?;
        Ok(Source { info_hash: meta.info_hash, name: meta.name.clone(), trackers, peers: vec![], meta: Some(meta) })
    }

    pub fn from_magnet(link: &str) -> Result<Source> {
        let q = link.trim().strip_prefix("magnet:?").context("o link precisa começar com magnet:?")?;
        let (mut hash, mut name, mut trackers, mut peers) = (None, None, Vec::new(), Vec::new());
        for (k, v) in q.split('&').filter_map(|p| p.split_once('=')) {
            let v = percent_decode(v);
            match k.split('.').next().unwrap_or(k) {
                "xt" => {
                    if let Some(h) = v.strip_prefix("urn:btih:") {
                        let raw = if h.len() == 40 { unhex(h) } else { base32(h) };
                        hash = raw.and_then(|r| Hash::try_from(r).ok());
                    }
                }
                "dn" => name = Some(v.replace('+', " ")),
                "tr" if !trackers.contains(&v) => trackers.push(v),
                "x" if k == "x.pe" => peers.extend(v.parse::<std::net::SocketAddr>().ok()),
                _ => {}
            }
        }
        let info_hash = hash.context("magnet sem info-hash v1 (btih) válido")?;
        let name = name.unwrap_or_else(|| hex(&info_hash));
        Ok(Source { info_hash, name, trackers, peers, meta: None })
    }
}

/// Link que outros clientes usam para baixar o torrent.
pub fn magnet<'a>(hash: &Hash, name: &str, trackers: impl IntoIterator<Item = &'a str>) -> String {
    let mut s = format!("magnet:?xt=urn:btih:{}&dn={}", hex(hash), percent_encode(name));
    for t in trackers {
        s += &format!("&tr={}", percent_encode(t));
    }
    s
}

fn percent_encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let dec = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten();
        match dec.and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(c) => {
                out.push(c);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn base32(s: &str) -> Option<Vec<u8>> {
    let (mut acc, mut bits, mut out) = (0u32, 0, Vec::new());
    for c in s.bytes() {
        let v = match c.to_ascii_uppercase() {
            c @ b'A'..=b'Z' => c - b'A',
            c @ b'2'..=b'7' => c - b'2' + 26,
            _ => return None,
        };
        acc = (acc << 5 | v as u32) & 0xffff;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomes_perigosos_ficam_inofensivos() {
        for bad in ["..", ".", "", "a/b", "..\\x", "C:", "nul", "com1.txt", "fim. "] {
            let s = safe_component(bad);
            assert!(!s.is_empty() && s != ".." && s != "." && !s.contains(['/', '\\', ':']), "{bad} -> {s}");
            assert!(!s.ends_with(['.', ' ']));
        }
        assert_eq!(safe_component("nul"), "_nul");
        assert_eq!(safe_component("ação.mkv"), "ação.mkv");
    }

    #[test]
    fn magnet_hex_e_base32() {
        let h = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Um%20teste&tr=udp%3A%2F%2Fx%3A1";
        let s = Source::from_magnet(h).unwrap();
        assert_eq!(hex(&s.info_hash), "0123456789abcdef0123456789abcdef01234567");
        assert_eq!((s.name.as_str(), s.trackers[0].as_str()), ("Um teste", "udp://x:1"));
        let b = Source::from_magnet("magnet:?xt=urn:btih:AERUKZ4JVPG66AJDIVTYTK6N54ASGRLH").unwrap();
        assert_eq!(b.info_hash, s.info_hash);
        assert!(Source::from_magnet("magnet:?dn=x").is_err());
    }

    #[test]
    fn magnet_gerado_volta_igual() {
        let s = Source::from_magnet(&magnet(&[7; 20], "Férias & praia #1", ["udp://x:1/announce"])).unwrap();
        assert_eq!((s.info_hash, s.name.as_str(), s.trackers[0].as_str()), ([7; 20], "Férias & praia #1", "udp://x:1/announce"));
    }

    #[test]
    fn arquivos_com_mesmo_nome_nao_colidem() {
        let mut info = b"d5:filesl".to_vec();
        for n in ["a.b", "A.b"] {
            info.extend(format!("d6:lengthi5e4:pathl3:{n}ee").bytes());
        }
        info.extend(b"e4:name1:t12:piece lengthi16384e6:pieces20:");
        info.extend([0u8; 20]);
        info.push(b'e');
        let m = Meta::from_info(&info).unwrap();
        assert_ne!(m.files[0].path.to_string_lossy().to_lowercase(), m.files[1].path.to_string_lossy().to_lowercase());
    }
}
