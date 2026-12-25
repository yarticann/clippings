/// Converts Windows QueryPerformanceCounter ticks into the same microsecond
/// unit used by WASAPI's GetBuffer QPC timestamp (100 ns units / 10).
///
/// The frequency must come from QueryPerformanceFrequency on the same machine.
/// DXGI LastPresentTime is a QPC counter value, not a 100 ns timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QpcClock {
    frequency: u64,
}

impl QpcClock {
    pub fn new(frequency: u64) -> Result<Self, &'static str> {
        if frequency == 0 {
            return Err("QPC frequency must be nonzero");
        }
        Ok(Self { frequency })
    }

    pub fn to_microseconds(self, qpc_ticks: i64) -> Result<u64, &'static str> {
        if qpc_ticks < 0 {
            return Err("QPC timestamp must be nonnegative");
        }
        let ticks = qpc_ticks as u128;
        let micros = ticks
            .checked_mul(1_000_000)
            .ok_or("QPC timestamp conversion overflow")?
            / self.frequency as u128;
        u64::try_from(micros).map_err(|_| "QPC timestamp exceeds u64 microseconds")
    }

    pub fn frequency(self) -> u64 {
        self.frequency
    }
}

/// Read the Windows QPC clock in the same units as WASAPI timestamps.
pub fn now_microseconds() -> Option<u64> {
    use std::sync::OnceLock;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
    static CLOCK: OnceLock<Option<QpcClock>> = OnceLock::new();
    let clock = CLOCK
        .get_or_init(|| {
            let mut frequency = 0i64;
            unsafe { QueryPerformanceFrequency(&mut frequency) }.ok()?;
            QpcClock::new(u64::try_from(frequency).ok()?).ok()
        })
        .as_ref()?;
    let mut ticks = 0i64;
    unsafe { QueryPerformanceCounter(&mut ticks) }.ok()?;
    clock.to_microseconds(ticks).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_qpc_ticks_to_microseconds() {
        let clock = QpcClock::new(10_000_000).unwrap();
        assert_eq!(clock.to_microseconds(12_345_678).unwrap(), 1_234_567);
    }

    #[test]
    fn preserves_fractional_microsecond_precision_by_integer_scaling() {
        let clock = QpcClock::new(3_000_000).unwrap();
        assert_eq!(clock.to_microseconds(3).unwrap(), 1);
        assert_eq!(clock.to_microseconds(6).unwrap(), 2);
    }

    #[test]
    fn rejects_invalid_frequency_and_timestamp() {
        assert!(QpcClock::new(0).is_err());
        assert!(
            QpcClock::new(10_000_000)
                .unwrap()
                .to_microseconds(-1)
                .is_err()
        );
    }
}
