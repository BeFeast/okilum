//! Sparse, content-free observation after the frame that follows a mutation.
use crate::diagnostic_trace::Trace;
use okilum_shell_editor::projection::SourceStamp;

/// Monotonic stamp of the opt-in `editor_latency_frame` events, on a clock an
/// external probe can read too: Python's `time.monotonic_ns()` on Linux
/// (CLOCK_MONOTONIC) and macOS (CLOCK_UPTIME_RAW), `time.perf_counter_ns()` on
/// Windows (QueryPerformanceCounter). Diagnostic writer latency and wall-clock
/// adjustments are excluded from the samples.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn now_ns() -> u64 {
    #[cfg(target_os = "linux")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    #[cfg(target_os = "macos")]
    const CLOCK: libc::clockid_t = libc::CLOCK_UPTIME_RAW;
    let mut time = std::mem::MaybeUninit::<libc::timespec>::uninit();
    // SAFETY: clock_gettime initializes the correctly sized writable timespec.
    let result = unsafe { libc::clock_gettime(CLOCK, time.as_mut_ptr()) };
    assert_eq!(result, 0, "editor diagnostic monotonic clock failed");
    // SAFETY: successful clock_gettime initialized time.
    let time = unsafe { time.assume_init() };
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

#[cfg(windows)]
pub fn now_ns() -> u64 {
    use windows_sys::Win32::System::Performance::{
        QueryPerformanceCounter, QueryPerformanceFrequency,
    };
    // The frequency is fixed at boot.
    static FREQUENCY: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let frequency = *FREQUENCY.get_or_init(|| {
        let mut frequency = 0i64;
        // SAFETY: the pointer is valid for one i64 write.
        let ok = unsafe { QueryPerformanceFrequency(&mut frequency) };
        assert!(
            ok != 0 && frequency > 0,
            "editor diagnostic clock frequency failed"
        );
        frequency as u64
    });
    let mut ticks = 0i64;
    // SAFETY: the pointer is valid for one i64 write.
    let ok = unsafe { QueryPerformanceCounter(&mut ticks) };
    assert!(ok != 0, "editor diagnostic monotonic clock failed");
    ticks_to_ns(ticks as u64, frequency)
}

/// Widened, because ticks times 1e9 leaves u64 after about half an hour of
/// uptime at the usual 10 MHz counter.
#[cfg(any(windows, test))]
fn ticks_to_ns(ticks: u64, frequency: u64) -> u64 {
    (u128::from(ticks) * 1_000_000_000 / u128::from(frequency)) as u64
}

#[derive(Default)]
struct Samples {
    count: u64,
    slow: u64,
    sum_ms: f64,
    max_ms: f64,
    renders: u64,
    max_renders: u64,
    since: Option<std::time::Instant>,
    last_slow: Option<std::time::Instant>,
}

pub fn record(
    trace: &Trace,
    stamp: SourceStamp,
    bytes: usize,
    elapsed: std::time::Duration,
    renders: u64,
) {
    static SAMPLES: std::sync::Mutex<Samples> = std::sync::Mutex::new(Samples {
        count: 0,
        slow: 0,
        sum_ms: 0.,
        max_ms: 0.,
        renders: 0,
        max_renders: 0,
        since: None,
        last_slow: None,
    });
    let ms = elapsed.as_secs_f64() * 1000.;
    let now = std::time::Instant::now();
    let mut samples = SAMPLES.lock().unwrap_or_else(|e| e.into_inner());
    let since = *samples.since.get_or_insert(now);
    samples.count += 1;
    samples.slow += u64::from(ms > 32.);
    samples.sum_ms += ms;
    samples.max_ms = samples.max_ms.max(ms);
    samples.renders += renders;
    samples.max_renders = samples.max_renders.max(renders);
    // One detailed slow observation per second, plus an aggregate. A typing
    // burst must not evict panic/save/index evidence from feedback's 250 lines.
    if ms > 32.
        && samples
            .last_slow
            .is_none_or(|last| now.duration_since(last).as_secs() >= 1)
    {
        samples.last_slow = Some(now);
        trace.event(
            "source_mutation_frame",
            serde_json::json!({
                "duration_ms":ms, "bytes":bytes, "document":stamp.document,
                "generation":stamp.generation, "reader_renders":renders,
                "scope":"mutation-through-painted-frame; process-wide render counter"
            }),
        );
    }
    if samples.count >= 32 || now.duration_since(since).as_secs() >= 2 {
        trace.event(
            "source_mutation_frames",
            serde_json::json!({
                "count":samples.count, "slow_over_32_ms":samples.slow,
                "mean_ms":samples.sum_ms / samples.count as f64, "max_ms":samples.max_ms,
                "mean_reader_renders":samples.renders as f64 / samples.count as f64,
                "max_reader_renders":samples.max_renders,
                "scope":"mutation-through-painted-frame; process-wide overlapping-inclusive"
            }),
        );
        let last_slow = samples.last_slow;
        *samples = Samples {
            since: Some(now),
            last_slow,
            ..Default::default()
        };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn counter_ticks_convert_without_overflow() {
        assert_eq!(super::ticks_to_ns(1, 10_000_000), 100);
        assert_eq!(super::ticks_to_ns(3, 3_000_000_000), 1);
        // 30 days of uptime at 10 MHz; a u64 product would have wrapped.
        let seconds = 30 * 24 * 60 * 60;
        assert_eq!(
            super::ticks_to_ns(seconds * 10_000_000 + 7, 10_000_000),
            seconds * 1_000_000_000 + 700
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    #[test]
    fn stamps_advance_in_nanoseconds() {
        let outer = std::time::Instant::now();
        let before = super::now_ns();
        let inner = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(20));
        let slept = inner.elapsed().as_nanos() as u64;
        let measured = super::now_ns() - before;
        let total = outer.elapsed().as_nanos() as u64;
        // Bracketed by the standard clock; 1 ms allows for its rounding.
        assert!(
            measured + 1_000_000 >= slept && measured <= total + 1_000_000,
            "{slept} <= {measured} <= {total}"
        );
    }
}
