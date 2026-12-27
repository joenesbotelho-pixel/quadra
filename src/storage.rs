//! O arquivo principal. Só o consolidador escreve aqui, e só peças validadas.
use crate::meta::{Meta, sha1};
use anyhow::{Context, Result, bail};
use std::fs::{File, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

pub struct Storage {
    meta: Arc<Meta>,
    dir: PathBuf,
    handles: Vec<Mutex<Option<(Arc<File>, bool)>>>,
}

impl Storage {
    pub fn new(meta: Arc<Meta>, dir: PathBuf) -> Self {
        let handles = meta.files.iter().map(|_| Mutex::new(None)).collect();
        Self { meta, dir, handles }
    }

    pub fn any_file_exists(&self) -> bool {
        self.meta.files.iter().any(|f| !f.pad && self.dir.join(&f.path).exists())
    }

    fn open(&self, i: usize, write: bool) -> io::Result<Arc<File>> {
        let mut slot = self.handles[i].lock().unwrap();
        if let Some((f, w)) = &*slot
            && (*w || !write)
        {
            return Ok(f.clone());
        }
        let entry = &self.meta.files[i];
        let path = self.dir.join(&entry.path);
        let f = if write {
            if let Some(p) = path.parent() {
                std::fs::create_dir_all(p)?;
            }
            let f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path)?;
            let len = f.metadata()?.len();
            if len > entry.len {
                return Err(io::Error::other(format!(
                    "já existe outro arquivo, maior, em {}. Escolha outra pasta",
                    path.display()
                )));
            }
            if len < entry.len {
                sparse(&f);
                f.set_len(entry.len)?;
            }
            f
        } else {
            File::open(&path)?
        };
        let f = Arc::new(f);
        *slot = Some((f.clone(), write));
        Ok(f)
    }

    /// Chama `op(arquivo, posição no arquivo, trecho do buffer)` para cada arquivo tocado.
    fn each(&self, start: u64, len: usize, mut op: impl FnMut(usize, u64, std::ops::Range<usize>) -> io::Result<()>) -> io::Result<()> {
        let end = start + len as u64;
        let first = self.meta.files.partition_point(|f| f.offset + f.len <= start);
        for (i, f) in self.meta.files.iter().enumerate().skip(first) {
            if f.offset >= end {
                break;
            }
            let (a, b) = (start.max(f.offset), end.min(f.offset + f.len));
            if a < b {
                op(i, a - f.offset, (a - start) as usize..(b - start) as usize)?;
            }
        }
        Ok(())
    }

    pub fn read(&self, start: u64, buf: &mut [u8]) -> io::Result<()> {
        self.each(start, buf.len(), |i, pos, r| {
            if self.meta.files[i].pad {
                buf[r].fill(0);
                return Ok(());
            }
            read_at(&*self.open(i, false)?, pos, &mut buf[r])
        })
    }

    pub fn write(&self, start: u64, buf: &[u8]) -> io::Result<()> {
        self.each(start, buf.len(), |i, pos, r| {
            if self.meta.files[i].pad {
                return Ok(());
            }
            write_at(&*self.open(i, true)?, pos, &buf[r])
        })
    }

    pub fn verify(&self, piece: u32) -> bool {
        let mut buf = vec![0; self.meta.piece_size(piece)];
        let start = piece as u64 * self.meta.piece_len as u64;
        self.read(start, &mut buf).is_ok() && sha1(&buf) == self.meta.hashes[piece as usize]
    }

    /// Grava uma peça já validada e, se pedido, relê do disco para confirmar.
    pub fn consolidate(&self, piece: u32, data: &[u8], reread: bool) -> Result<()> {
        let start = piece as u64 * self.meta.piece_len as u64;
        self.write(start, data).context("não foi possível gravar no disco")?;
        if reread && !self.verify(piece) {
            bail!("o disco devolveu dados diferentes dos gravados (peça {piece})");
        }
        Ok(())
    }

    /// Arquivos vazios não pertencem a nenhuma peça; são criados no final.
    pub fn finish(&self, wanted: &[bool]) -> io::Result<()> {
        for (i, f) in self.meta.files.iter().enumerate() {
            if f.len == 0 && !f.pad && wanted[i] && !self.dir.join(&f.path).exists() {
                self.open(i, true)?;
            }
            if let Some((h, true)) = &*self.handles[i].lock().unwrap() {
                h.sync_data()?;
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn sparse(f: &File) {
    use std::os::windows::io::AsRawHandle;
    const FSCTL_SET_SPARSE: u32 = 0x900c4;
    let mut n = 0;
    // Sem isso o NTFS preenche com zeros tudo que vem antes da primeira escrita.
    // Se o sistema de arquivos não suportar, apenas fica mais lento.
    unsafe {
        windows_sys::Win32::System::IO::DeviceIoControl(
            f.as_raw_handle(),
            FSCTL_SET_SPARSE,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            &mut n,
            std::ptr::null_mut(),
        );
    }
}
#[cfg(not(windows))]
fn sparse(_: &File) {}

#[cfg(windows)]
fn read_at(f: &File, mut pos: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_read(buf, pos)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        pos += n as u64;
    }
    Ok(())
}
#[cfg(windows)]
fn write_at(f: &File, mut pos: u64, mut buf: &[u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, pos)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        pos += n as u64;
    }
    Ok(())
}
#[cfg(unix)]
fn read_at(f: &File, pos: u64, buf: &mut [u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(f, buf, pos)
}
#[cfg(unix)]
fn write_at(f: &File, pos: u64, buf: &[u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(f, buf, pos)
}
