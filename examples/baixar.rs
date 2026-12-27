//! Linha de comando para testes: baixar <arquivo.torrent | magnet> <pasta> [segundos] [peers por motor]
use quadra::{meta::Source, session::Session, torrent::{Settings, Status}};
use std::sync::atomic::Ordering::Relaxed;

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let dir = std::path::PathBuf::from(&a[2]);
    let limit: u64 = a.get(3).map_or(Ok(60), |s| s.parse())?;
    let peers_per_engine = a.get(4).map_or(Ok(40), |s| s.parse())?;
    let s = Session::open(dir.join("dados"), Some(Settings { dir: dir.clone(), peers_per_engine, ..Default::default() }))?;
    let src = if a[1].starts_with("magnet:") { Source::from_magnet(&a[1])? } else { Source::from_torrent(&std::fs::read(&a[1])?)? };
    let t = s.add(src, dir)?;
    for n in 0..limit / 3 {
        std::thread::sleep(std::time::Duration::from_secs(3));
        let i = t.inner.lock().unwrap();
        let done = i.owner.iter().filter(|o| **o != 0).count();
        let rate: Vec<String> = t.engines.iter().map(|e| format!("{:.1}", e.rate_down.load(Relaxed) as f64 / 1048576.0)).collect();
        let peers: Vec<usize> = i.run.as_ref().map(|r| { let p = r.peers.lock().unwrap(); (0..8).map(|e| p.iter().filter(|p| p.engine == e).count()).collect() }).unwrap_or_default();
        println!("{:>3}s motores {} {:?} {done}/{} MiB/s {rate:?} peers {peers:?} conhecidos {}", (n + 1) * 3, t.active.load(Relaxed), i.status, i.owner.len(), t.pool.lock().unwrap().len());
        if let Some(r) = i.run.as_ref().filter(|_| n % 5 == 4) {
            let p = r.peers.lock().unwrap();
            for e in 0..t.active.load(Relaxed) {
                let mut v: Vec<_> = p.iter().filter(|p| p.engine == e).collect();
                v.sort_by_key(|p| std::cmp::Reverse(p.rate_down.load(Relaxed)));
                let top: Vec<String> = v.iter().take(4).map(|p| format!("{:.1}", p.rate_down.load(Relaxed) as f64 / 1048576.0)).collect();
                let idle = v.iter().filter(|p| p.rate_down.load(Relaxed) < 10 * 1024).count();
                let choked = v.iter().filter(|p| p.choked_by.load(Relaxed)).count();
                println!("     motor {} melhores peers {top:?}; {} peers, {idle} parados, {choked} nos bloqueando", e + 1, v.len());
            }
        }
        if i.status == Status::Seeding { break; }
    }
    let i = t.inner.lock().unwrap();
    let by: Vec<_> = (1..=8).map(|e| i.owner.iter().filter(|o| **o == e).count()).collect();
    let sum = |f: fn(&quadra::torrent::EngineStat) -> u64| t.engines.iter().map(f).sum::<u64>() as f64 / 1048576.0;
    println!("recebido {:.0} MiB, repetido {:.0} MiB", sum(|e| e.down.load(Relaxed)), sum(|e| e.wasted.load(Relaxed)));
    println!("peças por motor {by:?}; recusadas {}", t.engines.iter().map(|e| e.rejected.load(Relaxed)).sum::<u64>());
    for tr in &i.trackers { println!("{} -> {}", tr.url, tr.state); }
    Ok(())
}
