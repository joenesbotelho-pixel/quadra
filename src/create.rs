//! Transforma um arquivo ou pasta do disco em um torrent pronto para compartilhar.
use crate::meta::{Source, sha1};
use anyhow::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::SystemTime;

/// Acompanha a leitura dos arquivos e permite interrompê-la.
#[derive(Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

struct Item {
    path: PathBuf,
    /// Componentes do caminho dentro da pasta; vazio quando é um arquivo só.
    parts: Vec<String>,
    len: u64,
    modified: Option<SystemTime>,
}

/// Lê `path` e devolve o torrent e a pasta onde ele está. Nada é gravado no disco.
pub fn from_path(path: &Path, trackers: Vec<String>, p: &Progress) -> Result<(Source, PathBuf)> {
    let path = std::path::absolute(path)?;
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        bail!("escolha uma pasta, não um disco inteiro");
    };
    let name = name.to_str().context("o nome tem caracteres inválidos")?;
    let single = std::fs::metadata(&path).with_context(|| format!("não foi possível abrir {}", path.display()))?.is_file();
    let mut items = Vec::new();
    if single {
        items.push(item(path.clone(), vec![])?);
    } else {
        scan(&path, &[], &mut items, p)?;
        items.sort_by(|a, b| a.parts.cmp(&b.parts));
    }
    let total: u64 = items.iter().map(|i| i.len).sum();
    ensure!(total > 0, "não há nada para compartilhar: está vazio");
    p.total.store(total, Relaxed);

    let piece_len = piece_len(total);
    let hashes = hash(&items, piece_len, p)?;
    for i in &items {
        let now = item(i.path.clone(), vec![])?;
        ensure!((now.len, now.modified) == (i.len, i.modified), "{} mudou durante a leitura. Tente de novo", i.path.display());
    }

    // As chaves de um dicionário bencode ficam em ordem alfabética.
    let mut info = b"d".to_vec();
    if single {
        info.extend(format!("6:lengthi{total}e").bytes());
    } else {
        info.extend(b"5:filesl");
        for i in &items {
            info.extend(format!("d6:lengthi{}e4:pathl", i.len).bytes());
            for c in &i.parts {
                info.extend(format!("{}:{c}", c.len()).bytes());
            }
            info.extend(b"ee");
        }
        info.extend(b"e");
    }
    info.extend(format!("4:name{}:{name}12:piece lengthi{piece_len}e6:pieces{}:", name.len(), hashes.len()).bytes());
    info.extend(hashes);
    info.extend(b"e");

    let src = Source::from_info(&info, trackers)?;
    // Nomes que seriam trocados ao baixar também não seriam encontrados aqui.
    let meta = src.meta.as_ref().context("sem metadados")?;
    for (f, i) in meta.files.iter().zip(&items) {
        ensure!(dir.join(&f.path) == i.path, "nome de arquivo não suportado: {}", i.path.display());
    }
    Ok((src, dir.to_path_buf()))
}

fn item(path: PathBuf, parts: Vec<String>) -> Result<Item> {
    let m = std::fs::metadata(&path).with_context(|| format!("não foi possível ler {}", path.display()))?;
    Ok(Item { path, parts, len: m.len(), modified: m.modified().ok() })
}

fn scan(dir: &Path, parts: &[String], out: &mut Vec<Item>, p: &Progress) -> Result<()> {
    let list = std::fs::read_dir(dir).with_context(|| format!("não foi possível ler {}", dir.display()))?;
    for e in list {
        ensure!(!p.cancel.load(Relaxed), "cancelado");
        let e = e?;
        let kind = e.file_type()?;
        let name = e.file_name().into_string().ok().with_context(|| format!("nome de arquivo não suportado: {}", e.path().display()))?;
        // Atalhos de sistema podem apontar para fora da pasta ou em círculos.
        if kind.is_symlink() || ["desktop.ini", "thumbs.db", ".ds_store"].contains(&name.to_lowercase().as_str()) {
            continue;
        }
        let parts = [parts, &[name]].concat();
        if kind.is_dir() {
            scan(&e.path(), &parts, out, p)?;
        } else {
            out.push(item(e.path(), parts)?);
        }
    }
    Ok(())
}

/// Potência de dois que resulta em cerca de mil a duas mil peças.
fn piece_len(total: u64) -> u64 {
    (total / 2000).clamp(64 << 10, 16 << 20).next_power_of_two()
}

fn hash(items: &[Item], piece_len: u64, p: &Progress) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut piece = Vec::with_capacity(piece_len as usize);
    for i in items {
        let fail = || format!("não foi possível ler {}", i.path.display());
        let mut f = File::open(&i.path).with_context(fail)?;
        let mut left = i.len;
        while left > 0 {
            ensure!(!p.cancel.load(Relaxed), "cancelado");
            let want = left.min(piece_len - piece.len() as u64);
            let n = f.by_ref().take(want).read_to_end(&mut piece).with_context(fail)? as u64;
            ensure!(n == want, "{} mudou durante a leitura. Tente de novo", i.path.display());
            left -= n;
            p.done.fetch_add(n, Relaxed);
            if piece.len() as u64 == piece_len {
                out.extend(sha1(&piece));
                piece.clear();
            }
        }
    }
    if !piece.is_empty() {
        out.extend(sha1(&piece));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tamanho_de_peca_acompanha_o_total() {
        assert_eq!(piece_len(1), 64 << 10);
        assert_eq!(piece_len(4 << 30), 4 << 20);
        assert_eq!(piece_len(1 << 50), 16 << 20);
    }
}
