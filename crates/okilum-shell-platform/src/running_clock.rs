//! Thread CPU clock helpers for native toolbar timing gates (#2810).
use std::time::{Duration, Instant};

/// Thread CPU clock with sub-millisecond resolution. GetThreadTimes ticks at
/// 15.6 ms on Windows, too coarse for a 16 ms budget, so Windows counts thread
/// cycles and converts them with a rate calibrated on this thread. Windows
/// counts those cycles with the time-stamp counter, so the rate is constant
/// only on a CPU with an invariant TSC; `calibrate` requires one.
#[cfg(target_os = "windows")]
pub struct RunningClock {
    cycles_per_ms: f64,
}

#[cfg(target_os = "windows")]
impl RunningClock {
    fn cycles() -> u64 {
        use windows_sys::Win32::System::{
            Threading::GetCurrentThread, WindowsProgramming::QueryThreadCycleTime,
        };
        let mut cycles = 0;
        // SAFETY: the current-thread pseudo handle is valid and the output
        // points to live storage for this synchronous call.
        let ok = unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut cycles) };
        assert_ne!(ok, 0, "QueryThreadCycleTime failed on the native UI thread");
        cycles
    }

    /// An invariant TSC (CPUID 0x8000_0007, EDX bit 8) ticks at one rate in
    /// every P-, C- and T-state, so one calibrated rate converts every frame.
    /// Without it the counter may slow inside a frame and read short.
    #[cfg(target_arch = "x86_64")]
    fn require_invariant_tsc() {
        use std::arch::x86_64::__cpuid;
        // Leaf 0x8000_0007 is read only after the maximum extended leaf
        // confirms it exists.
        let max = __cpuid(0x8000_0000).eax;
        let power = (max >= 0x8000_0007).then(|| __cpuid(0x8000_0007).edx);
        let invariant = power.is_some_and(|edx| edx & (1 << 8) != 0);
        diagnostic_println!("CODE2810_INVARIANT_TSC max_leaf={max:#x} invariant={invariant}");
        assert!(
            invariant,
            "thread cycles can only be converted to time with an invariant TSC"
        );
    }

    #[cfg(not(target_arch = "x86_64"))]
    fn require_invariant_tsc() {
        panic!("the Windows Running meter needs an x86_64 invariant TSC");
    }

    /// Cycles only accrue while the thread runs, so preemption during a spin
    /// lowers the measured rate, and a low rate overstates Running time. The
    /// highest of several spins is kept.
    fn calibrate() -> Self {
        Self::require_invariant_tsc();
        let mut best = 0f64;
        for _ in 0..5 {
            let (wall, cycles) = (Instant::now(), Self::cycles());
            while wall.elapsed() < Duration::from_millis(20) {
                std::hint::spin_loop();
            }
            let ms = wall.elapsed().as_secs_f64() * 1000.;
            best = best.max((Self::cycles() - cycles) as f64 / ms);
        }
        assert!(best > 0., "thread cycle counter did not advance");
        Self {
            cycles_per_ms: best,
        }
    }

    pub fn now_ms(&self) -> f64 {
        Self::cycles() as f64 / self.cycles_per_ms
    }
}

#[cfg(unix)]
pub struct RunningClock;

#[cfg(unix)]
impl RunningClock {
    fn calibrate() -> Self {
        Self
    }

    pub fn now_ms(&self) -> f64 {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `t` is live storage for this synchronous call.
        let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        assert_eq!(
            ok, 0,
            "thread CPU clock unavailable on the native UI thread"
        );
        t.tv_sec as f64 * 1000. + t.tv_nsec as f64 / 1_000_000.
    }
}

impl RunningClock {
    /// Thread CPU clock for gates that must ignore scheduler preemption.
    pub fn thread() -> Self {
        Self::calibrate()
    }

    /// Positive control: a 20 ms busy spin must read as Running time, so a
    /// meter that reports zero cannot pass the per-frame Running gate. The
    /// best of five spins counts: a hosted runner may preempt any one of them.
    pub fn verified() -> Self {
        let clock = Self::calibrate();
        let mut best = (0f64, 0f64);
        for _ in 0..5 {
            let (wall, running) = (Instant::now(), clock.now_ms());
            while wall.elapsed() < Duration::from_millis(20) {
                std::hint::spin_loop();
            }
            let spin = (
                wall.elapsed().as_secs_f64() * 1000.,
                clock.now_ms() - running,
            );
            diagnostic_println!(
                "CODE2810_RUNNING_CONTROL wall_ms={} running_ms={}",
                spin.0,
                spin.1
            );
            if spin.1 > best.1 {
                best = spin;
            }
        }
        let (wall_ms, running_ms) = best;
        assert!(
            running_ms >= 18.,
            "thread Running meter missed a 20 ms busy spin: {running_ms} ms of {wall_ms} ms"
        );
        clock
    }
}
