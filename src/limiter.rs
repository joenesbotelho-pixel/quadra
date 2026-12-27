use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

/// Limitador de banda por tempo virtual. Taxa 0 significa sem limite.
pub struct Limiter {
    rate: AtomicU64,
    next: Mutex<Instant>,
}

impl Limiter {
    pub fn new(rate: u64) -> Self {
        Self { rate: AtomicU64::new(rate), next: Mutex::new(Instant::now()) }
    }
    pub fn set(&self, rate: u64) {
        self.rate.store(rate, Relaxed);
        *self.next.lock().unwrap() = Instant::now();
    }
    /// Verdadeiro quando há dados esperando vaga, isto é, o limite está cheio.
    pub fn saturated(&self) -> bool {
        self.rate.load(Relaxed) > 0 && *self.next.lock().unwrap() > Instant::now()
    }
    /// Reserva a vez para `bytes` e devolve o instante em que podem passar.
    pub fn reserve(&self, bytes: usize) -> Instant {
        let now = Instant::now();
        let rate = self.rate.load(Relaxed);
        if rate == 0 {
            return now;
        }
        let mut next = self.next.lock().unwrap();
        let start = (*next).max(now);
        *next = start + Duration::from_secs_f64(bytes as f64 / rate as f64);
        start
    }
    pub async fn take(&self, bytes: usize) {
        if self.rate.load(Relaxed) > 0 {
            sleep_until(self.reserve(bytes)).await;
        }
    }
}
