//! Descobre quantos motores a banda livre comporta: liga mais um, mede, e só
//! mantém se a velocidade subir de verdade.

/// Ganho mínimo de velocidade para um motor novo continuar ligado.
const GAIN: f64 = 1.08;
/// Abaixo disto (bytes/s) faltam peers, não motores.
const MIN_RATE: f64 = 64.0 * 1024.0;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Step {
    Hold,
    Add,
    /// Desliga o motor que estava em teste.
    Drop,
}

pub struct Scaler {
    trial: Option<f64>,
    rest: u32,
    backoff: u32,
}

impl Default for Scaler {
    fn default() -> Self {
        // A primeira janela é só aquecimento: a velocidade ainda está subindo sozinha.
        Self { trial: None, rest: 1, backoff: 4 }
    }
}

impl Scaler {
    /// Chamado uma vez por janela de medição, com a velocidade média recente.
    /// `limited` indica que o limite escolhido pelo usuário já está sendo atingido.
    pub fn step(&mut self, active: usize, max: usize, rate: f64, limited: bool) -> Step {
        if let Some(before) = self.trial.take() {
            if rate < before * GAIN {
                // Banda ou peers esgotados: espera cada vez mais até tentar de novo.
                self.rest = self.backoff;
                self.backoff = (self.backoff * 2).min(24);
                return Step::Drop;
            }
            self.backoff = 4;
        } else if self.rest > 0 {
            self.rest -= 1;
            return Step::Hold;
        }
        if limited || active >= max || rate < MIN_RATE {
            return Step::Hold;
        }
        self.trial = Some(rate);
        Step::Add
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Simula um enlace em que cada motor consegue 1 MB/s até o teto.
    fn run(cap: f64, limited: bool, windows: usize) -> usize {
        let (mut s, mut n) = (Scaler::default(), 4);
        for _ in 0..windows {
            match s.step(n, 8, (n as f64 * 1e6).min(cap), limited) {
                Step::Add => n += 1,
                Step::Drop => n -= 1,
                Step::Hold => {}
            }
        }
        n
    }

    #[test]
    fn cresce_so_enquanto_ha_banda() {
        assert_eq!(run(100e6, false, 12), 8);
        assert_eq!(run(6e6, false, 5), 6);
        assert_eq!(run(2e6, false, 4), 4, "banda cheia: volta ao número inicial");
        assert_eq!(run(100e6, true, 12), 4, "respeita o limite do usuário");
        assert_eq!(run(0.0, false, 12), 4, "sem velocidade, mais motores não ajudam");
    }
}
