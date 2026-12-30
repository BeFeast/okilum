//! Linux cold start (#3563): build GPUI's render pipelines into Mesa's
//! on-disk shader cache before the first window needs them.
//!
//! gpui-pre-wgpu creates its nine render pipelines one after another on the
//! main thread, inside the first `open_window`. With an empty Mesa shader
//! cache (the first launch, and the first after a Mesa or GPUI shader change)
//! Intel's Vulkan driver compiles each one: ~115 ms headless on Iris Xe, and
//! ~190 ms of the 256 ms `window_platform_create` on idunn. With the cache
//! warm the same pipelines take ~11 ms.
//!
//! A short-lived helper process (this binary, [`CHILD_FLAG`]) compiles the
//! same pipelines on its own Vulkan device, one thread each, while GPUI
//! connects to the display. When it exits, the results are in Mesa's cache.
//! The app never loads Vulkan for the warm-up, so a driver that stalls or
//! crashes in the helper cannot hold the loader lock GPUI needs or take the
//! app down. The first window of any kind waits for the helper right before
//! opening (after CPU-only app initialization), at most [`WAIT_LIMIT`] after
//! it started. On timeout the helper is killed and the window compiles what is
//! still missing, as before; it never compiles alongside a running helper.
//!
//! The helper writes a marker into the app's cache directory only after
//! every pipeline compiled without a device error. The marker is keyed by
//! the shaders, the installed Vulkan drivers (ICD manifests and the size and
//! mtime of their libraries) and `MESA_SHADER_CACHE_DIR`, all read without
//! loading Vulkan. With it, later launches start no helper and do not wait.
//!
//! The helper compiles all nine pipelines, not a first-frame subset: the
//! renderer creates every one inside `open_window`, so whatever the helper
//! left out would compile on the UI thread (T460, #3563: no helper at all is
//! 39 ms slower than waiting). A subset needs lazy creation in GPUI first.
//!
//! Scope: on by default only where the cache reuse was measured, a single
//! Intel GPU on Mesa's ANV driver (idunn, Iris Xe, Wayland): GPUI picks that
//! Vulkan adapter and a BGRA surface there, and `window_platform_create`
//! drops to the warm time, which shows that its pipelines hit. ANV's key
//! does not include the blend state (measured), so the Wayland renderer's
//! premultiplied pipelines and its later straight-alpha rebuild both hit.
//! `OKILUM_GPU_WARMUP=1` enables any single hardware Vulkan adapter,
//! `OKILUM_GPU_WARMUP=0` disables it.
//!
//! `gpu_warmup/*.wgsl` are byte-identical copies of `gpui_renderer_wgpu` 0.3.0's
//! shaders (Apache-2.0, Zed Industries). The cache key covers the compiled
//! SPIR-V, so a copy that drifts on a GPUI upgrade only loses the gain;
//! `shaders_match_gpui` fails when it does. It also reads the renderer's
//! uniform structs, bind group layouts and `create_pipeline` calls and fails
//! when the pipeline state below no longer matches them. The marker hashes
//! that state ([`pipeline_fingerprint`]), so editing it re-warms by itself.

use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use gpui_wgpu::wgpu;
use sha2::{Digest, Sha256};

/// Callback for emitting structured launch-trace events without depending on
/// `okilum-shell`'s `reader_diagnostics::Trace`.
pub type TraceEventSink = Arc<dyn Fn(&'static str, serde_json::Value) + Send + Sync>;

const SHADERS: &str = concat!(
    include_str!("gpu_warmup/shaders.wgsl"),
    include_str!("gpu_warmup/shaders_storage.wgsl"),
);
const SUBPIXEL_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("gpu_warmup/shaders.wgsl"),
    include_str!("gpu_warmup/shaders_storage.wgsl"),
    include_str!("gpu_warmup/shaders_subpixel.wgsl"),
);

/// The hidden first argument that makes this binary the warm-up helper.
pub const CHILD_FLAG: &str = "--gpu-pipeline-warmup-helper";
/// Set by the parent to its pid; the helper refuses to run without a match.
const PARENT_ENV: &str = "OKILUM_GPU_WARMUP_PARENT";
/// Set by the parent to the fingerprint it looked for. Never a path: any
/// launcher can set it, so the helper validates it and picks the directory.
const FINGERPRINT_ENV: &str = "OKILUM_GPU_WARMUP_FINGERPRINT";

/// Longest the first window waits, counted from the helper's start. A cold
/// warm-up measured 67–127 ms on Iris Xe (4c/8t) and 185–225 ms on Skylake
/// HD 520 (2c/4t). Killing the helper at 150 ms left Mesa's cache cold
/// and forced single-threaded compilation inside `window_platform_create`
/// (~295 ms vs ~115 ms warm), turning the warm-up into a net regression (#3563).
/// Fast GPUs and warm launches still return as soon as the helper reports.
const WAIT_LIMIT: Duration = Duration::from_millis(350);

/// The helper gives up on its own after this, should the app not reap it.
const CHILD_DEADLINE: Duration = Duration::from_secs(10);

/// The surface format GPUI prefers and Mesa's Vulkan drivers offer.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;
/// The depth attachment format GPUI 0.3.0 attaches to every render pipeline.
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

const INTEL: u32 = 0x8086;
const ANV: &str = "Intel open-source Mesa driver";

struct Pending {
    done: mpsc::Receiver<&'static str>,
    child: Arc<Mutex<Option<Child>>>,
    aborted: Arc<AtomicBool>,
    #[cfg(test)]
    settled: Arc<AtomicBool>,
    started: Instant,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// In the helper process: compile, report one JSON line on stdout, exit.
pub fn child_entry() -> Option<i32> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new(CHILD_FLAG)) {
        return None;
    }
    // Internal only: exactly one argument, started by a still-living Okilum
    // that announced its pid (also closes the fork→prctl parent-death race).
    // SAFETY: `getppid` has no preconditions.
    let parent = unsafe { libc::getppid() };
    let announced = std::env::var(PARENT_ENV)
        .ok()
        .and_then(|pid| pid.parse::<i32>().ok());
    if args.next().is_some() || announced != Some(parent) {
        return Some(2);
    }
    set_helper_process_flags();
    std::thread::spawn(|| {
        std::thread::sleep(CHILD_DEADLINE);
        // SAFETY: `_exit` ends the process without running any handlers.
        unsafe { libc::_exit(3) }
    });
    match std::env::var("OKILUM_GPU_WARMUP_FAULT").as_deref() {
        // Validation hooks: a helper that hangs or dies natively.
        Ok("stall") => std::thread::sleep(CHILD_DEADLINE * 2),
        Ok("crash") => std::process::abort(),
        _ => {}
    }
    let forced = std::env::var_os("OKILUM_GPU_WARMUP").is_some_and(|value| value == "1");
    diagnostic_println!("{}", warm(forced));
    Some(0)
}

/// What the helper changes about its own process before it touches a driver.
fn set_helper_process_flags() {
    // After `exec`, not in `pre_exec`: helpers are spawned from a worker
    // thread; parent-death must track the process, not that thread exiting.
    // SAFETY: `prctl` on the calling process.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    // No core dump: the kernel keeps a crashed process, and its open stdout,
    // until the dump is written or the crash collector (apport,
    // systemd-coredump) is done, seconds later. The window would wait for it
    // until the limit. `execve` resets this flag, so the helper sets it itself.
    // SAFETY: plain `prctl` on the calling process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
}

/// Start the warm-up. Call once, before GPUI initializes. Only environment
/// checks run here: finding the GPUs, hashing the marker (120 KB of shaders,
/// the driver manifests) and spawning happen on a worker thread, also on the
/// ordinary warm launch that needs no helper.
pub fn start(trace: TraceEventSink) {
    let env = |name: &str| std::env::var_os(name);
    if let Some(reason) = disabled_reason(env) {
        trace("gpu_pipeline_warmup", off(reason));
        return;
    }
    let pending = supervise(
        move || {
            let forced = env("OKILUM_GPU_WARMUP").is_some_and(|value| value == "1");
            if !forced && !only_intel_gpus(drm_vendors()) {
                return Err(off("not a single Intel GPU"));
            }
            let fingerprint = marker_fingerprint();
            // Warm already: no helper, no Vulkan.
            if marker_path(&fingerprint).is_some_and(|marker| marker.exists()) {
                return Err(skipped("already warm"));
            }
            Ok(helper_command(env, &fingerprint))
        },
        trace,
        Duration::ZERO,
    );
    *PENDING.lock().unwrap_or_else(|error| error.into_inner()) = Some(pending);
}

fn helper_command(env: impl Fn(&str) -> Option<std::ffi::OsString>, fingerprint: &str) -> Command {
    // `/proc/self/exe` pins this process's own image: a package update that
    // replaces the installed file cannot make the helper a different build.
    let mut command = Command::new("/proc/self/exe");
    command
        .arg(CHILD_FLAG)
        .env(PARENT_ENV, std::process::id().to_string())
        // The window waits for the helper, so it does not hash the marker again.
        // A driver replaced in between leaves the old driver's marker, which the
        // next launch no longer looks for: it warms again.
        .env(FINGERPRINT_ENV, fingerprint);
    // Default warmup only targets Intel ANV. Loading unrelated Mesa ICDs
    // (and their dependencies) delays the first window even when enumeration
    // ultimately returns just Intel. Filter known non-Intel manifests only in
    // the helper. Older loaders ignore this hint. Never change user filters,
    // forced warmup on other GPUs, or the renderer's own adapter selection.
    if env("OKILUM_GPU_WARMUP").is_none_or(|value| value != "1")
        && env("VK_LOADER_DRIVERS_SELECT").is_none()
        && env("VK_LOADER_DRIVERS_DISABLE").is_none()
    {
        command.env(
            "VK_LOADER_DRIVERS_DISABLE",
            "radeon_icd*,nouveau_icd*,asahi_icd*,lvp_icd*,gfxstream_vk_icd*,virtio_icd*",
        );
    }
    command
}

/// Prepare and start the helper on a background thread, so neither `prepare`
/// nor `Command::spawn()` (which waits for the child's `exec` on Linux) can
/// stall startup. `prepare` returns the helper's command, or the event details
/// when no helper is needed, which releases the waiter at once. The helper's
/// one stdout line (or its end) releases the waiter; a supervisor thread reaps
/// it and logs.
/// `exec_delay` runs in the child's `pre_exec` hook (tests only: simulates a
/// slow executable load).
fn supervise(
    prepare: impl FnOnce() -> Result<Command, serde_json::Value> + Send + 'static,
    trace: TraceEventSink,
    exec_delay: Duration,
) -> Pending {
    supervise_on(std::thread::Builder::new(), prepare, trace, exec_delay)
}

/// [`supervise`] on a thread started from `worker`. When that thread cannot
/// start, there is no helper: the failure is logged, the waiter is released
/// and the window compiles its pipelines itself.
fn supervise_on(
    worker: std::thread::Builder,
    prepare: impl FnOnce() -> Result<Command, serde_json::Value> + Send + 'static,
    trace: TraceEventSink,
    exec_delay: Duration,
) -> Pending {
    let started = Instant::now();
    let child = Arc::new(Mutex::new(None));
    let aborted = Arc::new(AtomicBool::new(false));
    let settled = Arc::new(AtomicBool::new(false));
    let (send, done) = mpsc::sync_channel(1);
    let release = Arc::new(Mutex::new(Some(send)));
    let spawn_child = Arc::clone(&child);
    let spawn_aborted = Arc::clone(&aborted);
    let spawn_settled = Arc::clone(&settled);
    let spawn_started = started;
    let worker_trace = trace.clone();

    fn release_waiter(
        release: &Arc<Mutex<Option<mpsc::SyncSender<&'static str>>>>,
        outcome: &'static str,
    ) {
        if let Some(send) = release
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = send.send(outcome);
        }
    }

    let worker = worker
        .name("gpu-warmup-spawn".into())
        .spawn(move || {
            let mut command = match prepare() {
                Ok(command) => command,
                Err(details) => {
                    release_waiter(&release, "skipped");
                    spawn_settled.store(true, Ordering::Release);
                    trace("gpu_pipeline_warmup", details);
                    return;
                }
            };
            if spawn_aborted.load(Ordering::Acquire) {
                // The window stopped waiting and compiles by itself.
                spawn_settled.store(true, Ordering::Release);
                trace("gpu_pipeline_warmup", skipped("prepared too late"));
                return;
            }
            configure_helper(&mut command, exec_delay);
            match command.spawn() {
                Ok(mut spawned) => {
                    if spawn_aborted.load(Ordering::Acquire) {
                        let _ = spawned.kill();
                        let _ = spawned.wait();
                        // Do not release the waiter: `finish` may already have
                        // dropped the receiver; a belated send could rendezvous
                        // with a later helper's channel if memory is reused.
                        spawn_settled.store(true, Ordering::Release);
                        return;
                    }
                    let stdout = spawned
                        .stdout
                        .take()
                        .expect("helper stdout was not piped");
                    *spawn_child
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()) = Some(spawned);
                    let reaped = Arc::clone(&spawn_child);
                    let killer = Arc::clone(&spawn_child);
                    let supervise_aborted = Arc::clone(&spawn_aborted);
                    let supervise_trace = trace.clone();
                    let supervise_settled = Arc::clone(&spawn_settled);
                    let supervise_release = Arc::clone(&release);
                    let supervise = std::thread::Builder::new()
                        .name("gpu-warmup".into())
                        .spawn(move || {
                            struct Settle<'a>(&'a AtomicBool);
                            impl Drop for Settle<'_> {
                                fn drop(&mut self) {
                                    self.0.store(true, Ordering::Release);
                                }
                            }
                            let _settle = Settle(&supervise_settled);
                            let mut line = String::new();
                            let mut reader = std::io::BufReader::new(stdout);
                            let helper_exited = || {
                                reaped
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .as_mut()
                                    .and_then(|child| child.try_wait().ok().flatten())
                                    .is_some()
                            };
                            let _ = reader.read_line(&mut line);
                            if line.trim().is_empty() && !helper_exited() {
                                while !supervise_aborted.load(Ordering::Acquire)
                                    && !helper_exited()
                                {
                                    std::thread::sleep(Duration::from_millis(5));
                                }
                            }
                            let mut details = serde_json::from_str(line.trim()).unwrap_or_else(
                                |_| {
                                    serde_json::json!({ "outcome": "failed", "error": "no helper report" })
                                },
                            );
                            let wait_outcome = match details
                                .get("outcome")
                                .and_then(serde_json::Value::as_str)
                            {
                                Some("built" | "skipped") => "ready",
                                _ => "failed",
                            };
                            release_waiter(&supervise_release, wait_outcome);
                            if supervise_aborted.load(Ordering::Acquire) {
                                if let Some(child) = reaped
                                    .lock()
                                    .unwrap_or_else(|error| error.into_inner())
                                    .as_mut()
                                {
                                    let _ = child.kill();
                                }
                            }
                            let status = loop {
                                let polled = {
                                    let mut guard = reaped
                                        .lock()
                                        .unwrap_or_else(|error| error.into_inner());
                                    let Some(child) = guard.as_mut() else {
                                        break Ok(None);
                                    };
                                    child.try_wait()
                                };
                                match polled {
                                    Ok(Some(status)) => break Ok(Some(status)),
                                    Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                                    Err(error) => break Err(error),
                                }
                            };
                            details["duration_ms"] =
                                (spawn_started.elapsed().as_secs_f64() * 1000.).into();
                            details["exit"] = match status {
                                Ok(Some(status)) => format!("{status}").into(),
                                Ok(None) => serde_json::Value::Null,
                                Err(error) => error.to_string().into(),
                            };
                            supervise_trace("gpu_pipeline_warmup", details);
                        });
                    match supervise {
                        Ok(handle) => {
                            let _ = handle.join();
                        }
                        Err(error) => {
                            release_waiter(&release, "failed");
                            if let Some(child) = killer
                                .lock()
                                .unwrap_or_else(|error| error.into_inner())
                                .as_mut()
                            {
                                let _ = child.kill();
                                let _ = child.wait();
                            }
                            spawn_settled.store(true, Ordering::Release);
                            trace(
                                "gpu_pipeline_warmup",
                                serde_json::json!({
                                    "outcome": "failed",
                                    "error": error.to_string(),
                                }),
                            );
                        }
                    }
                }
                Err(error) => {
                    release_waiter(&release, "failed");
                    spawn_settled.store(true, Ordering::Release);
                    trace(
                        "gpu_pipeline_warmup",
                        serde_json::json!({ "outcome": "failed", "error": error.to_string() }),
                    );
                }
            }
        });
    if let Err(error) = worker {
        // The closure was dropped with the only sender, so `finish` returns
        // "failed" at once.
        settled.store(true, Ordering::Release);
        worker_trace(
            "gpu_pipeline_warmup",
            serde_json::json!({ "outcome": "failed", "error": error.to_string() }),
        );
    }
    Pending {
        done,
        child,
        aborted,
        #[cfg(test)]
        settled,
        started,
    }
}

fn configure_helper(command: &mut Command, exec_delay: Duration) {
    use std::os::unix::process::CommandExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let delay_secs = exec_delay.as_secs() as libc::c_uint;
    if delay_secs > 0 {
        // SAFETY: `sleep` is async-signal-safe in the child's `pre_exec` hook.
        unsafe {
            command.pre_exec(move || {
                libc::sleep(delay_secs);
                Ok(())
            });
        }
    }
}

/// Before the first window's renderer exists: let a running helper finish,
/// or kill it at the limit.
pub fn wait<F: Fn(&'static str, serde_json::Value)>(trace: Option<F>) {
    let Some(pending) = PENDING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    else {
        return;
    };
    let waiting = Instant::now();
    let outcome = finish(pending, WAIT_LIMIT);
    if let Some(trace) = trace {
        trace(
            "gpu_pipeline_warmup_wait",
            serde_json::json!({
                "outcome": outcome,
                "waited_ms": waiting.elapsed().as_secs_f64() * 1000.,
            }),
        );
    }
}

fn finish(pending: Pending, limit: Duration) -> &'static str {
    // A helper that already finished while CPU-only app init ran must not be
    // treated as timed out if `wait` is reached after `pending.started + limit`.
    match pending.done.try_recv() {
        Ok(outcome) => return outcome,
        Err(mpsc::TryRecvError::Disconnected) => return "failed",
        Err(mpsc::TryRecvError::Empty) => {}
    }
    let deadline = pending.started + limit;
    loop {
        if Instant::now() >= deadline {
            break;
        }
        let slice = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(20));
        match pending.done.recv_timeout(slice) {
            Ok(outcome) => return outcome,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return "failed",
        }
    }
    pending.aborted.store(true, Ordering::Release);
    // Reaped only under this lock, so the pid is still ours.
    if let Some(child) = pending
        .child
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .as_mut()
    {
        let _ = child.kill();
    }
    "timeout"
}

fn disabled_reason(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<&'static str> {
    let set = |name: &str| {
        env(name).is_some_and(|value| {
            matches!(
                value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "y"
            )
        })
    };
    if env("OKILUM_GPU_WARMUP").is_some_and(|value| value == "0") {
        Some("OKILUM_GPU_WARMUP=0")
    } else if set("MESA_SHADER_CACHE_DISABLE") {
        // Nothing would survive the helper.
        Some("MESA_SHADER_CACHE_DISABLE")
    } else if ["VK_ICD_FILENAMES", "VK_DRIVER_FILES", "VK_ADD_DRIVER_FILES"]
        .iter()
        .any(|name| env(name).is_some())
    {
        // A user-selected driver cannot be fingerprinted reliably (#3726 review).
        Some("explicit Vulkan driver files")
    } else if env("ZED_DEVICE_ID").is_some() {
        // GPUI picks a user-chosen adapter; leave that path untouched.
        Some("ZED_DEVICE_ID")
    } else {
        None
    }
}

/// PCI vendor ids of the DRM cards (`/sys/class/drm/cardN/device/vendor`).
fn drm_vendors() -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.strip_prefix("card")
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .filter_map(|entry| std::fs::read_to_string(entry.path().join("device/vendor")).ok())
        .collect()
}

/// The default scope, checked without loading Vulkan: Intel GPUs only.
fn only_intel_gpus(vendors: Vec<String>) -> bool {
    !vendors.is_empty()
        && vendors.iter().all(|vendor| {
            u32::from_str_radix(vendor.trim().trim_start_matches("0x"), 16) == Ok(INTEL)
        })
}

fn off(reason: &str) -> serde_json::Value {
    serde_json::json!({ "outcome": "off", "reason": reason })
}

fn skipped(reason: &str) -> serde_json::Value {
    serde_json::json!({ "outcome": "skipped", "reason": reason })
}

/// Everything that decides whether Mesa's cache already holds the result.
/// `pipelines` is [`pipeline_fingerprint`]: any change to the pipeline state
/// the helper compiles gives a new marker, with no version to bump by hand.
fn marker_name(pipelines: &str, drivers: &str, mesa_cache: Option<&std::ffi::OsStr>) -> String {
    let mut hash = Sha256::new();
    for part in [
        pipelines.as_bytes(),
        SHADERS.as_bytes(),
        SUBPIXEL_SHADERS.as_bytes(),
        drivers.as_bytes(),
        mesa_cache.map_or(&[][..], |dir| dir.as_encoded_bytes()),
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())[..32].to_owned()
}

/// The installed Vulkan drivers, read without loading them: each ICD
/// manifest and the size and mtime of its library. A Mesa upgrade replaces
/// `libvulkan_intel.so`, so its marker no longer matches.
fn vulkan_drivers() -> String {
    let mut parts: Vec<String> = ["VK_ICD_FILENAMES", "VK_DRIVER_FILES", "VK_ADD_DRIVER_FILES"]
        .iter()
        .map(|name| format!("{name}={:?}", std::env::var_os(name)))
        .collect();
    for dir in [
        "/usr/share/vulkan/icd.d",
        "/usr/local/share/vulkan/icd.d",
        "/etc/vulkan/icd.d",
    ] {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut manifests: Vec<_> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        manifests.sort();
        for manifest in manifests {
            let Ok(text) = std::fs::read_to_string(&manifest) else {
                continue;
            };
            let library = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|json| json["ICD"]["library_path"].as_str().map(str::to_owned))
                .and_then(|library| locate_library(&manifest, &library));
            let library = library
                .and_then(|path| Some((std::fs::metadata(&path).ok()?, path)))
                .map(|(meta, path)| {
                    format!(
                        "{} {} {:?}",
                        path.display(),
                        meta.len(),
                        meta.modified().ok()
                    )
                });
            parts.push(format!("{}\n{text}\n{library:?}", manifest.display()));
        }
    }
    parts.join("\n")
}

fn locate_library(manifest: &std::path::Path, library: &str) -> Option<std::path::PathBuf> {
    let path = std::path::Path::new(library);
    if path.is_absolute() {
        return Some(path.to_owned());
    }
    if library.contains('/') {
        return manifest.parent().map(|dir| dir.join(path));
    }
    [
        "/usr/lib",
        "/usr/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/lib64",
        "/usr/local/lib",
    ]
    .iter()
    .map(|dir| std::path::Path::new(dir).join(path))
    .find(|path| path.exists())
}

/// The marker name for this build and driver set.
fn marker_fingerprint() -> String {
    marker_name(
        &pipeline_fingerprint(&pipeline_specs(true)),
        &vulkan_drivers(),
        std::env::var_os("MESA_SHADER_CACHE_DIR").as_deref(),
    )
}

/// Where the marker for `fingerprint` lives, or would.
fn marker_path(fingerprint: &str) -> Option<std::path::PathBuf> {
    marker_path_in(&marker_dir()?, fingerprint)
}

/// `None` unless `fingerprint` has exactly [`marker_name`]'s form, 32 lowercase
/// hex digits, so the result is always a direct child of `dir`.
fn marker_path_in(dir: &std::path::Path, fingerprint: &str) -> Option<std::path::PathBuf> {
    let valid = fingerprint.len() == 32
        && fingerprint
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    valid.then(|| dir.join(fingerprint))
}

/// Create the empty marker. An existing file is left as it is, never truncated.
fn write_marker(marker: &std::path::Path) {
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker);
}

fn marker_dir() -> Option<std::path::PathBuf> {
    crate::reader_cache::cache_base()
        .ok()
        .map(|base| base.join("okilum").join("gpu-pipelines"))
}

/// In the helper.
fn warm(forced: bool) -> serde_json::Value {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        flags: wgpu::InstanceFlags::default(),
        backend_options: wgpu::BackendOptions::default(),
        memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
        display: None,
    });
    let adapters: Vec<_> =
        futures::executor::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN))
            .into_iter()
            .filter(|adapter| adapter.get_info().device_type != wgpu::DeviceType::Cpu)
            .collect();
    let [adapter] = adapters.as_slice() else {
        return skipped(if adapters.is_empty() {
            "no hardware Vulkan adapter"
        } else {
            "several hardware adapters"
        });
    };
    let info = adapter.get_info();
    if !forced && (info.vendor != INTEL || info.driver != ANV) {
        return skipped("not Intel ANV");
    }
    // Without a valid fingerprint the pipelines still compile, unmarked.
    let marker = std::env::var(FINGERPRINT_ENV)
        .ok()
        .and_then(|fingerprint| marker_path(&fingerprint));
    let built = match build(adapter) {
        Ok(built) => built,
        Err(error) => return serde_json::json!({ "outcome": "failed", "error": error }),
    };
    // Every pipeline compiled and the device is gone. Markers of other
    // drivers or cache directories stay: another instance may use them.
    if let Some(marker) = marker {
        write_marker(&marker);
    }
    serde_json::json!({
        "outcome": "built",
        "pipelines": built.pipelines,
        "device_ms": built.device_ms,
        "pipelines_ms": built.pipelines_ms,
        "adapter": info.name,
        "driver": info.driver_info,
    })
}

struct Built {
    pipelines: usize,
    device_ms: f64,
    pipelines_ms: f64,
}

/// The device, bind group layouts and pipelines of `gpui_renderer_wgpu` 0.3.0
/// (`WgpuContext::create_device`, `WgpuRendererCore::create_bind_group_layouts`,
/// `WgpuRendererCore::create_pipelines`) for the storage-buffer path. `Ok` only
/// when every pipeline was created without a device error.
fn build(adapter: &wgpu::Adapter) -> Result<Built, String> {
    let started = Instant::now();
    let dual_source_blending = adapter
        .features()
        .contains(wgpu::Features::DUAL_SOURCE_BLENDING);
    let (device, _queue) = futures::executor::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("gpui_device"),
            required_features: if dual_source_blending {
                wgpu::Features::DUAL_SOURCE_BLENDING
            } else {
                wgpu::Features::empty()
            },
            required_limits: wgpu::Limits::downlevel_defaults()
                .using_resolution(adapter.limits())
                .using_alignment(adapter.limits()),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            default_queue: Default::default(),
        }),
    )
    .map_err(|error| error.to_string())?;
    let device_error: Arc<Mutex<Option<String>>> = Arc::default();
    let failed = Arc::new(AtomicBool::new(false));
    let recorded = Arc::clone(&device_error);
    let recorded_failed = Arc::clone(&failed);
    device.on_uncaptured_error(Arc::new(move |error| {
        recorded_failed.store(true, Ordering::Release);
        recorded
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(|| error.to_string());
    }));
    let device_ms = started.elapsed().as_secs_f64() * 1000.;
    let layouts = Layouts::new(&device);
    let specs = pipeline_specs(dual_source_blending);
    let (subpixel_specs, regular_specs): (Vec<_>, Vec<_>) =
        specs.iter().partition(|spec| spec.subpixel);
    let created = std::thread::scope(|scope| {
        // Parse/validate the subpixel WGSL shader module and compile its
        // pipeline(s) concurrently with the regular shader module and its
        // pipelines, so the two Naga passes overlap on multi-core CPUs (#3563).
        let subpixel_thread = (dual_source_blending && !subpixel_specs.is_empty()).then(|| {
            let (device, layouts, failed) = (&device, &layouts, &failed);
            std::thread::Builder::new()
                .name("gpu-warmup-subpixel".into())
                .spawn_scoped(scope, move || {
                    if failed.load(Ordering::Acquire) {
                        return 0usize;
                    }
                    let subpixel_module =
                        device.create_shader_module(wgpu::ShaderModuleDescriptor {
                            label: Some("gpui_subpixel_shaders"),
                            source: wgpu::ShaderSource::Wgsl(SUBPIXEL_SHADERS.into()),
                        });
                    if failed.load(Ordering::Acquire) {
                        return 0usize;
                    }
                    let mut count = 0usize;
                    for spec in subpixel_specs {
                        if failed.load(Ordering::Acquire) {
                            break;
                        }
                        drop(create_pipeline(device, layouts, &subpixel_module, spec));
                        count += 1;
                    }
                    count
                })
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_shaders"),
            source: wgpu::ShaderSource::Wgsl(SHADERS.into()),
        });
        let regular_created = if failed.load(Ordering::Acquire) {
            0usize
        } else {
            std::thread::scope(|inner| {
                let threads: Vec<_> = regular_specs
                    .into_iter()
                    .map(|spec| {
                        let (device, layouts, module, failed) =
                            (&device, &layouts, &module, &failed);
                        std::thread::Builder::new()
                            .name("gpu-warmup-pipeline".into())
                            .spawn_scoped(inner, move || {
                                if failed.load(Ordering::Acquire) {
                                    return;
                                }
                                drop(create_pipeline(device, layouts, module, spec));
                            })
                    })
                    .collect();
                // A thread that could not start or panicked counts as not compiled.
                threads
                    .into_iter()
                    .map(|thread| thread.is_ok_and(|thread| thread.join().is_ok()))
                    .filter(|compiled| *compiled)
                    .count()
            })
        };
        let subpixel_created = subpixel_thread
            .and_then(|thread| thread.ok()?.join().ok())
            .unwrap_or(0);
        regular_created + subpixel_created
    });
    if let Some(error) = device_error
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        return Err(error);
    }
    if created != specs.len() {
        return Err(format!("{created} of {} pipelines compiled", specs.len()));
    }
    Ok(Built {
        pipelines: specs.len(),
        device_ms,
        pipelines_ms: started.elapsed().as_secs_f64() * 1000. - device_ms,
    })
}

struct Layouts {
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    path_tiles: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    surfaces: wgpu::BindGroupLayout,
}

/// Sizes of `gpui_renderer_wgpu` 0.3.0's `GlobalParams`, `GammaParams` and
/// `SurfaceParams`; `shaders_match_gpui` derives them from the renderer source.
const GLOBAL_PARAMS_SIZE: u64 = 32;
const GAMMA_PARAMS_SIZE: u64 = 32;
const SURFACE_PARAMS_SIZE: u64 = 32;
/// The read-only storage bindings of `path_tiles_layout` on the storage-buffer
/// path (curves, paints and tiles).
const PATH_TILES_BINDINGS: [u32; 3] = [0, 1, 2];

/// The primitive state every GPUI 0.3.0 pipeline uses.
const PRIMITIVE: wgpu::PrimitiveState = wgpu::PrimitiveState {
    topology: wgpu::PrimitiveTopology::TriangleStrip,
    strip_index_format: None,
    front_face: wgpu::FrontFace::Ccw,
    cull_mode: None,
    polygon_mode: wgpu::PolygonMode::Fill,
    unclipped_depth: false,
    conservative: false,
};

/// The entries of `globals_layout`, `instances_layout`, `path_tiles_layout`,
/// `texture_layout` and `surfaces_layout`, in that order.
type LayoutTable = [(&'static str, Vec<wgpu::BindGroupLayoutEntry>); 5];

fn layout_entries() -> LayoutTable {
    use wgpu::ShaderStages as Stages;
    let uniform = |binding, visibility, size| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: std::num::NonZeroU64::new(size),
        },
        count: None,
    };
    let storage = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: Stages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Storage { read_only: true },
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    };
    let texture = |binding, visibility| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    };
    let sampler = |binding, visibility| wgpu::BindGroupLayoutEntry {
        binding,
        visibility,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    };
    [
        (
            "globals_layout",
            vec![
                uniform(0, Stages::VERTEX_FRAGMENT, GLOBAL_PARAMS_SIZE),
                uniform(1, Stages::FRAGMENT, GAMMA_PARAMS_SIZE),
            ],
        ),
        ("instances_layout", vec![storage(0)]),
        (
            "path_tiles_layout",
            PATH_TILES_BINDINGS.iter().map(|&b| storage(b)).collect(),
        ),
        (
            "texture_layout",
            vec![
                texture(0, Stages::VERTEX_FRAGMENT),
                sampler(1, Stages::VERTEX_FRAGMENT),
            ],
        ),
        (
            "surfaces_layout",
            vec![
                uniform(0, Stages::VERTEX_FRAGMENT, SURFACE_PARAMS_SIZE),
                texture(1, Stages::FRAGMENT),
                texture(2, Stages::FRAGMENT),
                sampler(3, Stages::FRAGMENT),
            ],
        ),
    ]
}

impl Layouts {
    fn new(device: &wgpu::Device) -> Self {
        let [globals, instances, path_tiles, texture, surfaces] =
            layout_entries().map(|(label, entries)| {
                device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some(label),
                    entries: &entries,
                })
            });
        Self {
            globals,
            instances,
            path_tiles,
            texture,
            surfaces,
        }
    }
}

fn depth_stencil(spec: &Spec) -> wgpu::DepthStencilState {
    wgpu::DepthStencilState {
        format: DEPTH_FORMAT,
        depth_write_enabled: Some(spec.depth_write_enabled),
        depth_compare: Some(wgpu::CompareFunction::Greater),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    }
}

/// Every piece of pipeline state the helper compiles besides the WGSL text:
/// the color format, the bind group layouts and each pipeline's spec,
/// primitive, depth-stencil and multisample state. Hashed into the marker.
fn pipeline_fingerprint(specs: &[Spec]) -> String {
    let pipelines: Vec<_> = specs
        .iter()
        .map(|spec| (spec, PRIMITIVE, depth_stencil(spec)))
        .collect();
    format!(
        "{:?}",
        (
            FORMAT,
            layout_entries(),
            wgpu::MultisampleState::default(),
            pipelines,
        )
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DataLayout {
    Instances,
    PathTiles,
    Surfaces,
}

#[derive(Debug)]
struct Spec {
    name: &'static str,
    vertex: &'static str,
    fragment: &'static str,
    data_layout: DataLayout,
    texture: bool,
    blend: Option<wgpu::BlendState>,
    write_mask: wgpu::ColorWrites,
    depth_write_enabled: bool,
    subpixel: bool,
}

fn pipeline_specs(dual_source_blending: bool) -> Vec<Spec> {
    let add = wgpu::BlendOperation::Add;
    let subpixel_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Src1,
            dst_factor: wgpu::BlendFactor::OneMinusSrc1,
            operation: add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: add,
        },
    };
    let spec = |name, vertex, fragment, texture| Spec {
        name,
        vertex,
        fragment,
        data_layout: DataLayout::Instances,
        texture,
        // An opaque window's blend; ANV's shader cache key does not depend on it.
        blend: Some(wgpu::BlendState::ALPHA_BLENDING),
        write_mask: wgpu::ColorWrites::ALL,
        depth_write_enabled: false,
        subpixel: false,
    };
    let mut specs = vec![
        spec("quads", "vs_quad", "fs_quad", false),
        Spec {
            blend: None,
            depth_write_enabled: true,
            ..spec("opaque_quads", "vs_opaque_quad", "fs_opaque_quad", false)
        },
        spec("shadows", "vs_shadow", "fs_shadow", false),
        Spec {
            data_layout: DataLayout::PathTiles,
            ..spec("path_tiles", "vs_path_tile", "fs_path_tile", false)
        },
        spec("underlines", "vs_underline", "fs_underline", false),
        spec("mono_sprites", "vs_mono_sprite", "fs_mono_sprite", true),
        spec("poly_sprites", "vs_poly_sprite", "fs_poly_sprite", true),
        Spec {
            data_layout: DataLayout::Surfaces,
            ..spec("surfaces", "vs_surface", "fs_surface", false)
        },
    ];
    if dual_source_blending {
        specs.push(Spec {
            blend: Some(subpixel_blend),
            write_mask: wgpu::ColorWrites::COLOR,
            subpixel: true,
            ..spec(
                "subpixel_sprites",
                "vs_mono_sprite",
                "fs_subpixel_sprite",
                true,
            )
        });
    }
    specs
}

fn create_pipeline(
    device: &wgpu::Device,
    layouts: &Layouts,
    module: &wgpu::ShaderModule,
    spec: &Spec,
) -> wgpu::RenderPipeline {
    let data = match spec.data_layout {
        DataLayout::Instances => &layouts.instances,
        DataLayout::PathTiles => &layouts.path_tiles,
        DataLayout::Surfaces => &layouts.surfaces,
    };
    let mut bind_group_layouts = vec![Some(&layouts.globals), Some(data)];
    if spec.texture {
        bind_group_layouts.push(Some(&layouts.texture));
    }
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some(&format!("{}_layout", spec.name)),
        bind_group_layouts: &bind_group_layouts,
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(spec.name),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some(spec.vertex),
            buffers: &[],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(spec.fragment),
            targets: &[Some(wgpu::ColorTargetState {
                format: FORMAT,
                blend: spec.blend,
                write_mask: spec.write_mask,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: PRIMITIVE,
        depth_stencil: Some(depth_stencil(spec)),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::MutexGuard;

    use super::*;

    /// `supervise` tests share process state; hold this for the whole test.
    struct SuperviseSession {
        _guard: MutexGuard<'static, ()>,
    }

    impl SuperviseSession {
        fn start() -> Self {
            Self {
                _guard: SUPERVISE.lock().unwrap_or_else(|error| error.into_inner()),
            }
        }
    }

    static SUPERVISE: Mutex<()> = Mutex::new(());

    /// Every crates.io registry copy of the locked gpui-pre-wgpu (sparse and
    /// git index caches can both hold it; all are checked). Read from Cargo.lock
    /// and the Cargo home rather than `cargo metadata`: an offline metadata
    /// call resolves every platform's packages, and the Linux suite only
    /// fetches Linux ones (accesskit_macos is missing there).
    fn gpui_wgpu_sources() -> Vec<std::path::PathBuf> {
        let lock = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock"));
        let entries: Vec<_> = lock
            .split("[[package]]")
            .filter(|entry| entry.contains("\nname = \"gpui_renderer_wgpu\"\n"))
            .collect();
        assert_eq!(entries.len(), 1, "one gpui_renderer_wgpu in Cargo.lock");
        assert!(
            entries[0]
                .contains("\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"),
            "gpui_renderer_wgpu no longer comes from crates.io; locate its source here"
        );
        let version = entries[0]
            .lines()
            .find_map(|line| line.strip_prefix("version = \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .expect("gpui_renderer_wgpu version in Cargo.lock");
        let home = std::env::var_os("CARGO_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| std::path::Path::new(&home).join(".cargo"))
            })
            .expect("CARGO_HOME or HOME");
        let registry = home.join("registry").join("src");
        let found: Vec<_> = std::fs::read_dir(&registry)
            .unwrap_or_else(|error| panic!("read {}: {error}", registry.display()))
            .filter_map(|index| {
                let index = index.ok()?.path();
                // crates.io caches: sparse `index.crates.io-*`, git `github.com-<hash>`
                // (the hash changed across Cargo releases). Every copy is checked.
                let name = index.file_name()?.to_str()?.to_owned();
                if !(name.starts_with("index.crates.io-") || name.starts_with("github.com-")) {
                    return None;
                }
                let src = index
                    .join(format!("gpui_renderer_wgpu-{version}"))
                    .join("src");
                src.join("shaders.wgsl").is_file().then_some(src)
            })
            .collect();
        assert!(
            !found.is_empty(),
            "gpui_renderer_wgpu {version} source not under {}",
            registry.display()
        );
        found
    }

    /// The copies must equal the shaders of the gpui-pre-wgpu in the build
    /// graph, or the warm-up compiles pipelines no window will ask for.
    #[test]
    fn shaders_match_gpui() {
        for source in gpui_wgpu_sources() {
            check_shaders(&source);
        }
    }

    fn check_shaders(source: &std::path::Path) {
        for (name, copy) in [
            ("shaders.wgsl", include_str!("gpu_warmup/shaders.wgsl")),
            (
                "shaders_storage.wgsl",
                include_str!("gpu_warmup/shaders_storage.wgsl"),
            ),
            (
                "shaders_subpixel.wgsl",
                include_str!("gpu_warmup/shaders_subpixel.wgsl"),
            ),
        ] {
            let upstream = std::fs::read_to_string(source.join(name)).unwrap();
            assert!(
                upstream == copy,
                "{name} differs from {}; copy it from there",
                source.display()
            );
        }
        let renderer = std::fs::read_to_string(source.join("wgpu_renderer.rs")).unwrap();
        let mismatches = renderer_mismatches(&renderer, &Expected::warmup());
        assert!(
            mismatches.is_empty(),
            "the warm-up's pipeline state differs from {}:\n{}",
            source.display(),
            mismatches.join("\n")
        );
    }

    /// What the warm-up builds, as `renderer_mismatches` compares it.
    struct Expected {
        specs: Vec<Spec>,
        path_tiles_bindings: Vec<u32>,
        /// `GlobalParams`, `GammaParams`, `SurfaceParams`.
        sizes: [u64; 3],
    }

    impl Expected {
        fn warmup() -> Self {
            Self {
                specs: pipeline_specs(true),
                path_tiles_bindings: PATH_TILES_BINDINGS.to_vec(),
                sizes: [GLOBAL_PARAMS_SIZE, GAMMA_PARAMS_SIZE, SURFACE_PARAMS_SIZE],
            }
        }
    }

    /// Every difference between `expected` and the pipelines, bind group
    /// layouts and uniform structs of `gpui_renderer_wgpu`'s `wgpu_renderer.rs`.
    fn renderer_mismatches(renderer: &str, expected: &Expected) -> Vec<String> {
        let mut out = Vec::new();
        uniform_mismatches(renderer, expected, &mut out);
        path_tiles_mismatches(renderer, &expected.path_tiles_bindings, &mut out);
        pipeline_mismatches(renderer, &expected.specs, &mut out);
        for needle in [
            "const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;",
            "format: DEPTH_FORMAT,",
            "depth_compare: Some(wgpu::CompareFunction::Greater),",
            "stencil: wgpu::StencilState::default(),",
            "bias: wgpu::DepthBiasState::default(),",
        ] {
            if !renderer.contains(needle) {
                out.push(format!("renderer no longer has `{needle}`"));
            }
        }
        out
    }

    /// The uniform sizes, summed from the renderer's `#[repr(C)]` structs, and
    /// the binding each one sizes.
    fn uniform_mismatches(renderer: &str, expected: &Expected, out: &mut Vec<String>) {
        for ((layout, binding, name), size) in [
            ("globals_layout", 0, "GlobalParams"),
            ("globals_layout", 1, "GammaParams"),
            ("surfaces_layout", 0, "SurfaceParams"),
        ]
        .into_iter()
        .zip(expected.sizes)
        {
            match struct_size(renderer, name) {
                Ok(actual) if actual == size => {}
                Ok(actual) => out.push(format!(
                    "{name} is {actual} bytes in the renderer, the warm-up uses {size}"
                )),
                Err(error) => out.push(error),
            }
            let found = descriptor(renderer, layout, 0).and_then(entries);
            let sized = found.and_then(|found| {
                found
                    .into_iter()
                    .find(|entry| entry.contains(&format!("binding: {binding},")))
            });
            if !sized.is_some_and(|entry| {
                entry.contains(&format!("std::mem::size_of::<{name}>() as u64"))
            }) {
                out.push(format!(
                    "{layout} binding {binding} is no longer sized by {name}"
                ));
            }
        }
    }

    /// Size of a `#[repr(C)]` struct of 4-byte scalars, arrays of them and
    /// other such structs (no padding is possible then). Any other field type
    /// is an error, so a GPUI change cannot be summed wrongly.
    fn struct_size(renderer: &str, name: &str) -> Result<u64, String> {
        let head = format!("struct {name} {{");
        let at = renderer
            .find(&head)
            .ok_or_else(|| format!("renderer has no `struct {name}`"))?;
        let attributes: Vec<&str> = renderer[..at]
            .lines()
            .rev()
            .map(str::trim)
            .take_while(|line| line.starts_with("#["))
            .collect();
        if !attributes.contains(&"#[repr(C)]") {
            return Err(format!("{name} is not #[repr(C)]"));
        }
        let body = &renderer[at + head.len()..];
        let body = &body[..body
            .find('}')
            .ok_or_else(|| format!("{name}: unterminated struct"))?];
        let body: String = body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut total = 0;
        for field in body.split(',').map(str::trim).filter(|f| !f.is_empty()) {
            let (_, ty) = field
                .split_once(':')
                .ok_or_else(|| format!("{name}: cannot read field `{field}`"))?;
            total += type_size(renderer, ty.trim())
                .map_err(|error| format!("{name}.{field}: {error}"))?;
        }
        Ok(total)
    }

    fn type_size(renderer: &str, ty: &str) -> Result<u64, String> {
        match ty {
            "f32" | "u32" | "i32" => Ok(4),
            _ if ty.starts_with('[') && ty.ends_with(']') => {
                let (element, count) = ty[1..ty.len() - 1]
                    .split_once(';')
                    .ok_or_else(|| format!("cannot read array type `{ty}`"))?;
                let count: u64 = count
                    .trim()
                    .parse()
                    .map_err(|_| format!("cannot read array length in `{ty}`"))?;
                Ok(type_size(renderer, element.trim())? * count)
            }
            _ if ty.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                struct_size(renderer, ty)
            }
            _ => Err(format!("unsupported field type `{ty}`")),
        }
    }

    /// The storage-buffer branch of `let path_tiles = if uses_texture_instance_data
    /// { … } else { … }`: its `path_tiles_layout` entries must be exactly the
    /// read-only storage bindings the warm-up creates. Bindings of other
    /// layouts do not count.
    fn path_tiles_mismatches(renderer: &str, expected: &[u32], out: &mut Vec<String>) {
        let found = (|| {
            let at = renderer.find("let path_tiles = if uses_texture_instance_data {")?;
            let open = at + renderer[at..].find('{')?;
            let then_end = open + 1 + block_len(&renderer[open + 1..])?;
            let rest = renderer[then_end + 1..]
                .trim_start()
                .strip_prefix("else {")?;
            let storage_branch = &rest[..block_len(rest)?];
            if !storage_branch.contains("label: Some(\"path_tiles_layout\"),") {
                return None;
            }
            entries(storage_branch)
        })();
        let Some(found) = found else {
            out.push("renderer's storage-buffer path_tiles_layout not found".into());
            return;
        };
        // `instance_data_entry` is binding 0, a read-only storage buffer
        // when the instance texture is not used.
        let instance_entry_is_storage = renderer
            .split("let instance_data_entry = wgpu::BindGroupLayoutEntry {")
            .nth(1)
            .and_then(|rest| rest.split("};").next())
            .is_some_and(|entry| {
                entry.contains("binding: 0,")
                    && entry.contains("ty: wgpu::BufferBindingType::Storage { read_only: true },")
                    && entry.contains("min_binding_size: None,")
            });
        if !instance_entry_is_storage {
            out.push("renderer's instance_data_entry is no longer storage binding 0".into());
        }
        let bindings: Vec<Option<u32>> = found
            .iter()
            .map(|entry| {
                if entry == "instance_data_entry" {
                    return Some(0);
                }
                let entry = entry.strip_prefix("wgpu::BindGroupLayoutEntry {")?;
                entry.contains("..instance_data_entry").then_some(())?;
                let after = entry.split("binding:").nth(1)?;
                after.split(',').next()?.trim().parse().ok()
            })
            .collect();
        if bindings != expected.iter().map(|&b| Some(b)).collect::<Vec<_>>() {
            out.push(format!(
                "path_tiles_layout storage bindings are {bindings:?} in the renderer, the warm-up uses {expected:?}"
            ));
        }
    }

    /// Each `create_pipeline(…)` call, read by argument position from the
    /// renderer's closure signature, against the matching spec.
    fn pipeline_mismatches(renderer: &str, specs: &[Spec], out: &mut Vec<String>) {
        let Some(params) = renderer
            .split("let create_pipeline = |")
            .nth(1)
            .and_then(|rest| rest.split('|').next())
            .map(|params| {
                split_top_level(params)
                    .into_iter()
                    .map(|param| param.split(':').next().unwrap_or("").trim().to_owned())
                    .collect::<Vec<_>>()
            })
        else {
            out.push("renderer has no create_pipeline closure".into());
            return;
        };
        let position = |name: &str| params.iter().position(|param| param == name);
        let [Some(name_at), Some(vs_at), Some(fs_at), Some(globals_at), Some(data_at), Some(texture_at), Some(topology_at), Some(targets_at), Some(depth_at), Some(module_at)] =
            [
                "name",
                "vs_entry",
                "fs_entry",
                "globals_layout",
                "data_layout",
                "texture_layout",
                "topology",
                "color_targets",
                "depth_write_enabled",
                "module",
            ]
            .map(position)
        else {
            out.push(format!("create_pipeline parameters changed: {params:?}"));
            return;
        };
        let calls: Vec<Vec<String>> = renderer
            .match_indices("create_pipeline(")
            .filter(|(at, _)| {
                !renderer[..*at]
                    .ends_with(|c: char| c == '.' || c == '_' || c.is_ascii_alphanumeric())
            })
            .filter_map(|(at, call)| {
                let args = &renderer[at + call.len()..];
                Some(split_top_level(&args[..block_len_paren(args)?]))
            })
            .collect();
        if calls.len() != specs.len() || calls.iter().any(|args| args.len() != params.len()) {
            out.push(format!(
                "renderer builds {} pipelines (argument counts {:?}), the warm-up {}",
                calls.len(),
                calls.iter().map(Vec::len).collect::<Vec<_>>(),
                specs.len()
            ));
            return;
        }
        for spec in specs {
            let Some(args) = calls
                .iter()
                .find(|args| args[name_at] == format!("\"{}\"", spec.name))
            else {
                out.push(format!(
                    "renderer has no create_pipeline call for {}",
                    spec.name
                ));
                continue;
            };
            let mut expect = |what: &str, actual: &str, wanted: &str| {
                if actual != wanted {
                    out.push(format!(
                        "{}: {what} is `{actual}` in the renderer, the warm-up uses `{wanted}`",
                        spec.name
                    ));
                }
            };
            expect(
                "vertex entry",
                &args[vs_at],
                &format!("\"{}\"", spec.vertex),
            );
            expect(
                "fragment entry",
                &args[fs_at],
                &format!("\"{}\"", spec.fragment),
            );
            expect("globals layout", &args[globals_at], "&layouts.globals");
            expect(
                "data layout",
                &args[data_at],
                match spec.data_layout {
                    DataLayout::Instances => "&layouts.instances",
                    DataLayout::PathTiles => "&layouts.path_tiles",
                    DataLayout::Surfaces => "&layouts.surfaces",
                },
            );
            expect(
                "texture layout",
                &args[texture_at],
                if spec.texture {
                    "Some(&layouts.texture)"
                } else {
                    "None"
                },
            );
            expect(
                "topology",
                &args[topology_at],
                "wgpu::PrimitiveTopology::TriangleStrip",
            );
            expect(
                "depth_write_enabled",
                &args[depth_at],
                if spec.depth_write_enabled {
                    "true"
                } else {
                    "false"
                },
            );
            expect(
                "module",
                &args[module_at],
                if spec.subpixel {
                    "subpixel_module"
                } else {
                    "&shader_module"
                },
            );
            let targets = &args[targets_at];
            // `color_target` is the shared ALL-writing, blended target.
            let renderer_blend_none = targets.contains("blend: None,");
            if renderer_blend_none != spec.blend.is_none() {
                out.push(format!(
                    "{}: renderer blend is {}, the warm-up's {:?}",
                    spec.name,
                    if renderer_blend_none { "None" } else { "Some" },
                    spec.blend
                ));
            }
            let renderer_color_only = targets.contains("write_mask: wgpu::ColorWrites::COLOR,");
            if renderer_color_only != (spec.write_mask == wgpu::ColorWrites::COLOR) {
                out.push(format!(
                    "{}: renderer write mask {} COLOR, the warm-up's is {:?}",
                    spec.name,
                    if renderer_color_only { "is" } else { "is not" },
                    spec.write_mask
                ));
            }
        }
    }

    /// The `entries: &[…]` list of the bind group layout labelled `label`
    /// inside `text` (the `nth` such label), split into entries.
    fn descriptor<'a>(text: &'a str, label: &str, nth: usize) -> Option<&'a str> {
        let needle = format!("label: Some(\"{label}\"),");
        let at = text.match_indices(&needle).nth(nth)?.0;
        let rest = &text[at..];
        Some(&rest[..block_len(rest)?])
    }

    fn entries(text: &str) -> Option<Vec<String>> {
        let at = text.find("entries: &[")? + "entries: &[".len();
        let rest = &text[at..];
        let end = bracket_len(rest, '[', ']')?;
        Some(split_top_level(&rest[..end]))
    }

    /// Length of `text` up to the `}` that closes a block already opened.
    fn block_len(text: &str) -> Option<usize> {
        bracket_len(text, '{', '}')
    }

    fn block_len_paren(text: &str) -> Option<usize> {
        bracket_len(text, '(', ')')
    }

    fn bracket_len(text: &str, open: char, close: char) -> Option<usize> {
        let mut depth = 0usize;
        let mut in_string = false;
        let mut previous = '\0';
        for (at, c) in text.char_indices() {
            if in_string {
                in_string = !(c == '"' && previous != '\\');
            } else if c == '"' {
                in_string = true;
            } else if c == open {
                depth += 1;
            } else if c == close {
                if depth == 0 {
                    return Some(at);
                }
                depth -= 1;
            }
            previous = c;
        }
        None
    }

    /// Split at commas outside brackets and strings; trimmed, empty dropped.
    fn split_top_level(text: &str) -> Vec<String> {
        let mut parts = Vec::new();
        let mut depth = 0usize;
        let mut in_string = false;
        let mut previous = '\0';
        let mut start = 0;
        for (at, c) in text.char_indices() {
            if in_string {
                in_string = !(c == '"' && previous != '\\');
            } else {
                match c {
                    '"' => in_string = true,
                    '(' | '[' | '{' | '<' => depth += 1,
                    ')' | ']' | '}' | '>' => depth = depth.saturating_sub(1),
                    ',' if depth == 0 => {
                        parts.push(text[start..at].trim().to_owned());
                        start = at + 1;
                    }
                    _ => {}
                }
            }
            previous = c;
        }
        parts.push(text[start..].trim().to_owned());
        parts.retain(|part| !part.is_empty());
        parts
    }

    /// A deliberately wrong spec, layout or renderer must make the parity
    /// check fail, each with its own message.
    #[test]
    fn renderer_check_catches_wrong_specs() {
        for source in gpui_wgpu_sources() {
            let renderer = std::fs::read_to_string(source.join("wgpu_renderer.rs")).unwrap();
            assert_eq!(
                renderer_mismatches(&renderer, &Expected::warmup()),
                Vec::<String>::new()
            );
            let fails = |expected: &Expected, renderer: &str, wanted: &str| {
                let mismatches = renderer_mismatches(renderer, expected);
                eprintln!("wrong spec → {mismatches:?}");
                assert!(
                    mismatches.iter().any(|m| m.contains(wanted)),
                    "expected a mismatch containing {wanted:?}, got {mismatches:?}"
                );
            };
            let mutated = |edit: &dyn Fn(&mut Expected)| {
                let mut expected = Expected::warmup();
                edit(&mut expected);
                expected
            };
            let spec = |name: &str, edit: &dyn Fn(&mut Spec)| {
                mutated(&|e| edit(e.specs.iter_mut().find(|s| s.name == name).unwrap()))
            };
            let edit_renderer = |from: &str, to: &str| {
                assert!(renderer.contains(from), "mutation target {from:?} gone");
                renderer.replacen(from, to, 1)
            };
            // 1. Uniform sizes come from the renderer's structs.
            fails(
                &mutated(&|e| e.sizes[0] = 28),
                &renderer,
                "GlobalParams is 32 bytes",
            );
            fails(
                &mutated(&|e| e.sizes[2] = 48),
                &renderer,
                "SurfaceParams is 32 bytes",
            );
            fails(
                &Expected::warmup(),
                &edit_renderer(
                    "    quad_count: u32,\n",
                    "    quad_count: u32,\n    extra: [f32; 2],\n",
                ),
                "GlobalParams is 40 bytes",
            );
            // 2. path_tiles bindings are read from path_tiles_layout alone:
            // dropping its binding 2 fails although globals/surfaces keep one.
            fails(
                &mutated(&|e| e.path_tiles_bindings = vec![0, 1]),
                &renderer,
                "path_tiles_layout storage bindings",
            );
            let storage_branch = renderer
                .split("let path_tiles = if uses_texture_instance_data {")
                .nth(1)
                .unwrap();
            let binding_2 = storage_branch
                .find("wgpu::BindGroupLayoutEntry {\n                        binding: 2,")
                .expect("path_tiles binding 2 entry");
            let entry_end = binding_2 + storage_branch[binding_2..].find("},").unwrap() + 2;
            let without_2 = renderer.replacen(&storage_branch[binding_2..entry_end], "", 1);
            assert!(
                without_2.contains("binding: 2,"),
                "other layouts still have binding 2"
            );
            fails(
                &Expected::warmup(),
                &without_2,
                "path_tiles_layout storage bindings are [Some(0), Some(1)]",
            );
            // 3. depth write is read per call, by argument position.
            fails(
                &spec("quads", &|s| s.depth_write_enabled = true),
                &renderer,
                "quads: depth_write_enabled is `false`",
            );
            fails(
                &spec("opaque_quads", &|s| s.depth_write_enabled = false),
                &renderer,
                "opaque_quads: depth_write_enabled is `true`",
            );
            // Other per-call state.
            fails(
                &spec("path_tiles", &|s| s.data_layout = DataLayout::Instances),
                &renderer,
                "path_tiles: data layout",
            );
            fails(
                &spec("shadows", &|s| s.texture = true),
                &renderer,
                "shadows: texture layout",
            );
            fails(
                &spec("quads", &|s| s.blend = None),
                &renderer,
                "quads: renderer blend is Some",
            );
            fails(
                &spec("subpixel_sprites", &|s| {
                    s.write_mask = wgpu::ColorWrites::ALL
                }),
                &renderer,
                "subpixel_sprites: renderer write mask is COLOR",
            );
            fails(
                &mutated(&|e| {
                    e.specs.pop();
                }),
                &renderer,
                "renderer builds 9 pipelines",
            );
        }
    }

    #[test]
    fn build_validates_all_pipelines_on_adapter() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN,
            flags: wgpu::InstanceFlags::VALIDATION,
            backend_options: wgpu::BackendOptions::default(),
            memory_budget_thresholds: wgpu::MemoryBudgetThresholds::default(),
            display: None,
        });
        let adapters =
            futures::executor::block_on(instance.enumerate_adapters(wgpu::Backends::VULKAN));
        let Some(adapter) = adapters
            .iter()
            .find(|a| a.get_info().device_type != wgpu::DeviceType::Cpu)
            .or_else(|| adapters.first())
        else {
            // Hosts without a Vulkan driver (the hosted CI images install no
            // lavapipe) cannot run this; the source parity checks above still
            // run there. A job that installs `mesa-vulkan-drivers` can set
            // OKILUM_REQUIRE_VULKAN_ADAPTER=1 so a missing adapter fails.
            assert!(
                std::env::var_os("OKILUM_REQUIRE_VULKAN_ADAPTER").is_none_or(|v| v != "1"),
                "OKILUM_REQUIRE_VULKAN_ADAPTER=1 but no Vulkan adapter (hardware or lavapipe)"
            );
            eprintln!(
                "gpu_warmup_validate: SKIPPED: no Vulkan adapter (hardware or lavapipe) on this host"
            );
            return;
        };
        let info = adapter.get_info();
        let dual_source_blending = adapter
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING);
        let expected = pipeline_specs(dual_source_blending).len();
        let built = build(adapter).expect("warmup pipeline creation failed wgpu validation");
        eprintln!(
            "gpu_warmup_validate: adapter={:?} type={:?} driver={:?} ({:?}) dual_source={} pipelines={} device_ms={:.2} pipelines_ms={:.2}",
            info.name,
            info.device_type,
            info.driver,
            info.driver_info,
            dual_source_blending,
            built.pipelines,
            built.device_ms,
            built.pipelines_ms,
        );
        assert_eq!(built.pipelines, expected);
    }

    /// When spawning the helper fails, startup must release immediately rather
    /// than blocking until `WAIT_LIMIT`.
    #[test]
    fn spawn_failure_releases_wait_immediately() {
        let _session = SuperviseSession::start();
        let started = Instant::now();
        let command = Command::new("/nonexistent-okilum-gpu-warmup-helper");
        let trace: TraceEventSink = Arc::new(|_, _| {});
        let pending = supervise(move || Ok(command), trace, Duration::ZERO);
        assert_eq!(finish(pending, Duration::from_secs(5)), "failed");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "spawn failure blocked wait for {:?}",
            started.elapsed()
        );
    }

    /// A helper that reports `outcome: failed` releases the wait immediately
    /// with `"failed"` rather than `"ready"`.
    #[test]
    fn failed_helper_report_releases_wait_immediately() {
        let session = SuperviseSession::start();
        let started = Instant::now();
        let (pending, _state) = pending(
            &session,
            "echo '{\"outcome\":\"failed\",\"error\":\"validation\"}'; sleep 30",
        );
        assert_eq!(finish(pending, Duration::from_secs(5)), "failed");
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "failed helper blocked wait for {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn specs_follow_dual_source_blending() {
        let names = |dual| -> Vec<_> {
            pipeline_specs(dual)
                .into_iter()
                .map(|spec| spec.name)
                .collect()
        };
        assert_eq!(names(false).len(), 8);
        assert_eq!(names(true).len(), 9);
        assert!(names(true).contains(&"subpixel_sprites"));
        // GPUI 0.3.0 draws paths as single-sampled `path_tiles` strips with its
        // own 3-binding storage layout; `opaque_quads` disables blending and
        // writes depth.
        let specs = pipeline_specs(false);
        assert!(!names(true).contains(&"path_rasterization"));
        let path = specs.iter().find(|spec| spec.name == "path_tiles").unwrap();
        assert_eq!(path.data_layout, DataLayout::PathTiles);
        assert!(!path.depth_write_enabled);
        let opaque = specs
            .iter()
            .find(|spec| spec.name == "opaque_quads")
            .unwrap();
        assert!(opaque.blend.is_none());
        assert!(opaque.depth_write_enabled);
    }

    #[test]
    fn opt_outs() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| std::ffi::OsString::from(value))
            }
        };
        assert_eq!(disabled_reason(env(&[])), None);
        assert_eq!(
            disabled_reason(env(&[("OKILUM_GPU_WARMUP", "0")])),
            Some("OKILUM_GPU_WARMUP=0")
        );
        assert_eq!(disabled_reason(env(&[("OKILUM_GPU_WARMUP", "1")])), None);
        assert_eq!(
            disabled_reason(env(&[("MESA_SHADER_CACHE_DISABLE", "true")])),
            Some("MESA_SHADER_CACHE_DISABLE")
        );
        assert_eq!(
            disabled_reason(env(&[("MESA_SHADER_CACHE_DISABLE", "false")])),
            None
        );
        assert_eq!(
            disabled_reason(env(&[("VK_DRIVER_FILES", "/opt/intel_icd.json")])),
            Some("explicit Vulkan driver files")
        );
        assert_eq!(
            disabled_reason(env(&[("ZED_DEVICE_ID", "0x9a49")])),
            Some("ZED_DEVICE_ID")
        );
    }

    #[test]
    fn only_default_warmup_filters_unrelated_drivers() {
        let filter = |setting: &str| {
            let command = helper_command(|key| (key == setting).then(|| "1".into()), "");
            command
                .get_envs()
                .find(|(key, _)| *key == "VK_LOADER_DRIVERS_DISABLE")
                .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
        };
        let default = filter("").unwrap();
        assert!(default.contains("radeon_icd*"));
        assert!(default.contains("lvp_icd*"));
        assert!(!default.contains("intel"));
        for setting in [
            "OKILUM_GPU_WARMUP",
            "VK_LOADER_DRIVERS_SELECT",
            "VK_LOADER_DRIVERS_DISABLE",
        ] {
            assert_eq!(filter(setting), None, "{setting}");
        }
    }

    #[test]
    fn default_scope_is_intel_only() {
        let v = |ids: &[&str]| ids.iter().map(|id| format!("{id}\n")).collect::<Vec<_>>();
        assert!(only_intel_gpus(v(&["0x8086"])));
        assert!(only_intel_gpus(v(&["0x8086", "0x8086"])));
        assert!(!only_intel_gpus(v(&["0x8086", "0x10de"])));
        assert!(!only_intel_gpus(v(&["0x1002"])));
        assert!(!only_intel_gpus(v(&[])));
    }

    /// The helper plus the directory its diagnostics go to.
    fn pending(_session: &SuperviseSession, script: &str) -> (Pending, tempfile::TempDir) {
        pending_with_exec_delay(_session, script, Duration::ZERO)
    }

    /// Like [`pending`], but stalls the spawning thread in the child's `pre_exec`
    /// hook (simulates a slow `exec`, for example a FUSE-backed image).
    fn pending_with_exec_delay(
        _session: &SuperviseSession,
        script: &str,
        delay: Duration,
    ) -> (Pending, tempfile::TempDir) {
        let state = tempfile::tempdir().unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        let trace: TraceEventSink = Arc::new(|_, _| {});
        (supervise(move || Ok(command), trace, delay), state)
    }

    fn wait_for_helper_slot(child: &Arc<Mutex<Option<Child>>>) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while child.lock().unwrap().is_none() {
            assert!(Instant::now() <= deadline, "helper spawn did not finish");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn child_reaped(child: &Arc<Mutex<Option<Child>>>) -> bool {
        child
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|child| child.try_wait().ok().flatten())
            .is_some()
    }

    /// A helper that hangs is killed at the limit; the window goes on.
    #[test]
    fn stalled_helper_is_killed_at_the_limit() {
        let session = SuperviseSession::start();
        let started = Instant::now();
        let (pending, _state) = pending(&session, "sleep 30");
        let child = Arc::clone(&pending.child);
        wait_for_helper_slot(&child);
        assert_eq!(finish(pending, Duration::from_millis(150)), "timeout");
        assert!(started.elapsed() < Duration::from_secs(2));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let reaped = child_reaped(&child);
            if reaped || Instant::now() > deadline {
                // Killed: either reaped here or by the supervisor thread.
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            Instant::now() <= deadline,
            "helper still running after kill"
        );
    }

    /// `Command::spawn` waits for `exec` on Linux; that wait must not run on
    /// the thread that calls `start`.
    #[test]
    fn helper_spawn_does_not_block_startup() {
        let session = SuperviseSession::start();
        let started = Instant::now();
        let (pending, _state) = pending_with_exec_delay(
            &session,
            "echo '{\"outcome\":\"built\"}'",
            Duration::from_secs(2),
        );
        assert!(started.elapsed() < Duration::from_millis(400));
        assert_eq!(finish(pending, Duration::from_secs(5)), "ready");
    }

    /// A trace and the events it logged.
    fn recorded() -> (
        TraceEventSink,
        mpsc::Receiver<(&'static str, serde_json::Value)>,
    ) {
        let (events, logged) = mpsc::channel();
        let events = Mutex::new(events);
        let trace: TraceEventSink = Arc::new(move |event, details| {
            let _ = events.lock().unwrap().send((event, details));
        });
        (trace, logged)
    }

    /// Finding the GPUs and hashing the marker must not run on the thread that
    /// calls `start`; a launch that needs no helper releases the window with
    /// the reason logged.
    #[test]
    fn preparation_does_not_block_startup() {
        let _session = SuperviseSession::start();
        let (trace, logged) = recorded();
        let (go, gate) = mpsc::channel::<()>();
        // Were `prepare` run here, the gate below would never open.
        let pending = supervise(
            move || {
                let opened = gate.recv_timeout(Duration::from_secs(5)).is_ok();
                Err(skipped(if opened { "already warm" } else { "blocked" }))
            },
            trace,
            Duration::ZERO,
        );
        go.send(()).unwrap();
        assert_eq!(finish(pending, Duration::from_secs(10)), "skipped");
        let (event, details) = logged.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event, "gpu_pipeline_warmup");
        assert_eq!(details, skipped("already warm"));
    }

    /// Preparation that outlasts the window's wait must not start a helper
    /// alongside the window's own compilation.
    #[test]
    fn late_preparation_starts_no_helper() {
        let _session = SuperviseSession::start();
        let (trace, logged) = recorded();
        let (go, gate) = mpsc::channel::<()>();
        let pending = supervise(
            move || {
                let _ = gate.recv_timeout(Duration::from_secs(5));
                let mut command = Command::new("sleep");
                command.arg("30");
                Ok(command)
            },
            trace,
            Duration::ZERO,
        );
        assert_eq!(finish(pending, Duration::from_millis(20)), "timeout");
        go.send(()).unwrap();
        // A helper that was spawned and then killed logs nothing.
        let (_, details) = logged.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(details, skipped("prepared too late"));
    }

    /// The helper gets the fingerprint the parent looked for, as a bare name
    /// it accepts, never one inherited from the user's environment.
    #[test]
    fn helper_gets_the_parents_fingerprint() {
        let fingerprint = marker_name("pipelines", "drivers", None);
        let command = helper_command(|_| None, &fingerprint);
        let (_, passed) = command
            .get_envs()
            .find(|(key, _)| *key == FINGERPRINT_ENV)
            .unwrap();
        assert_eq!(passed, Some(std::ffi::OsStr::new(&fingerprint)));
        let dir = std::path::Path::new("/cache/okilum/gpu-pipelines");
        assert_eq!(
            marker_path_in(dir, &fingerprint),
            Some(dir.join(&fingerprint))
        );
    }

    #[test]
    fn marker_path_accepts_only_fingerprints() {
        let dir = std::path::Path::new("/cache/okilum/gpu-pipelines");
        let valid = "0123456789abcdef0123456789abcdef";
        assert_eq!(marker_path_in(dir, valid), Some(dir.join(valid)));
        for invalid in [
            "",
            // Wrong length.
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            // Uppercase and non-hex, 32 bytes each.
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcdeg",
            "0123456789abcdef0123456789abcde\n",
            "0123456789abcdef0123456789abcd\u{e9}",
            // Paths, the first three 32 bytes long.
            "../../../../../../../home/u/note",
            "/home/user/documents/important.m",
            "0123456789abcdef/../../../../abc",
            "../note.md",
            "/etc/passwd",
        ] {
            assert_eq!(marker_path_in(dir, invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn writing_the_marker_never_truncates() {
        let cache = tempfile::tempdir().unwrap();
        let marker = cache.path().join("okilum/gpu-pipelines/marker");
        write_marker(&marker);
        assert_eq!(std::fs::read(&marker).unwrap(), b"");
        std::fs::write(&marker, b"kept").unwrap();
        write_marker(&marker);
        assert_eq!(std::fs::read(&marker).unwrap(), b"kept");
    }

    /// No worker thread (thread limit, memory): startup neither panics nor
    /// waits, and the failure is logged.
    #[test]
    fn worker_thread_failure_releases_wait_immediately() {
        let _session = SuperviseSession::start();
        let (trace, logged) = recorded();
        // No address space holds this stack, so the OS refuses the thread.
        let worker = std::thread::Builder::new().stack_size(1 << (usize::BITS - 2));
        let started = Instant::now();
        let pending = supervise_on(
            worker,
            || panic!("prepared without a worker thread"),
            trace,
            Duration::ZERO,
        );
        assert_eq!(finish(pending, Duration::from_secs(5)), "failed");
        assert!(started.elapsed() < Duration::from_millis(500));
        let (event, details) = logged.try_recv().unwrap();
        assert_eq!(event, "gpu_pipeline_warmup");
        assert_eq!(details["outcome"], "failed");
        assert!(details["error"].is_string());
    }

    /// A helper whose `exec` finishes after the first-window limit is killed.
    #[test]
    fn late_spawn_is_killed_after_the_limit() {
        let session = SuperviseSession::start();
        let started = Instant::now();
        let (pending, _state) =
            pending_with_exec_delay(&session, "sleep 30", Duration::from_secs(2));
        let settled = Arc::clone(&pending.settled);
        let child = Arc::clone(&pending.child);
        assert!(started.elapsed() < Duration::from_millis(400));
        assert_eq!(finish(pending, Duration::from_millis(150)), "timeout");
        let spawn_deadline = Instant::now() + Duration::from_secs(6);
        while !settled.load(Ordering::Acquire) {
            assert!(
                Instant::now() <= spawn_deadline,
                "spawn thread did not finish"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !child_reaped(&child) {
            if child.lock().unwrap().is_none() {
                break;
            }
            assert!(
                Instant::now() <= deadline,
                "helper still running after late spawn"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    const CRASHING_HELPER_ENV: &str = "OKILUM_TEST_CRASHING_GPU_WARMUP_HELPER";

    /// Not a test of its own: the process `crashed_helper_releases_the_window`
    /// starts as its helper. It sets itself up like the real one and crashes.
    #[test]
    fn crashing_helper_process() {
        if std::env::var_os(CRASHING_HELPER_ENV).is_none() {
            return;
        }
        set_helper_process_flags();
        // SAFETY: reads a flag of the calling process.
        let dumpable = unsafe { libc::prctl(libc::PR_GET_DUMPABLE) };
        if dumpable != 0 {
            std::process::exit(7);
        }
        std::process::abort();
    }

    /// A helper that dies natively releases the window by dying: no report,
    /// no limit, and no crash report to wait for first (#4367). A dumpable
    /// process is held by the host's crash collector for as long as that
    /// takes, so the order of events is checked here, not the time.
    #[test]
    fn crashed_helper_releases_the_window() {
        let _session = SuperviseSession::start();
        let (trace, logged) = recorded();
        // The test runner prints to stdout before the crash, which would count
        // as a report. The helper holds the pipe as descriptor 3 instead.
        let mut command = Command::new("sh");
        command
            .args(["-c", r#"exec "$0" "$@" 3>&1 >/dev/null"#])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", "gpu_warmup::tests::crashing_helper_process"])
            .env(CRASHING_HELPER_ENV, "1");
        let pending = supervise(move || Ok(command), trace, Duration::ZERO);
        // The limit only ends a hang; reaching it is "timeout", a failure.
        assert_eq!(finish(pending, Duration::from_secs(60)), "failed");
        let (event, details) = logged.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(event, "gpu_pipeline_warmup");
        assert_eq!(details["error"], "no helper report");
        // A handled crash report would add "(core dumped)"; exit status 7
        // means that the helper was left dumpable.
        assert_eq!(details["exit"], "signal: 6 (SIGABRT)");
    }

    #[test]
    fn finished_helper_releases_the_window() {
        let session = SuperviseSession::start();
        let (pending, _state) = pending(&session, "echo '{\"outcome\":\"built\"}'; sleep 30");
        assert_eq!(finish(pending, Duration::from_secs(5)), "ready");
    }

    /// Regression guard (#3563): slower Intel GPUs (e.g. Skylake HD 520 2c/4t)
    /// need ~185–194 ms to compile all 9 pipelines on a cold Mesa cache.
    /// `WAIT_LIMIT` must let such a helper finish rather than killing it early
    /// and forcing single-threaded compilation in `window_platform_create`.
    #[test]
    fn wait_limit_covers_slow_intel_cold_warmup() {
        assert!(
            WAIT_LIMIT >= Duration::from_millis(300),
            "WAIT_LIMIT ({WAIT_LIMIT:?}) is too short for cold Intel HD 520 warmup"
        );
        let session = SuperviseSession::start();
        let (pending, _state) = pending(&session, "sleep 0.2; echo '{\"outcome\":\"built\"}'");
        assert_eq!(
            finish(pending, WAIT_LIMIT),
            "ready",
            "a 200 ms helper must complete within WAIT_LIMIT ({WAIT_LIMIT:?})"
        );
    }

    /// When CPU-only startup overlaps the warmup past `limit`, a helper that
    /// already reported ready must still return `"ready"` without waiting.
    #[test]
    fn completed_helper_after_deadline_is_ready() {
        let session = SuperviseSession::start();
        let (pending, _state) = pending(&session, "echo '{\"outcome\":\"built\"}'");
        let settled = Arc::clone(&pending.settled);
        let wait_limit = Duration::from_millis(20);
        let settle_deadline = Instant::now() + Duration::from_secs(5);
        while !settled.load(Ordering::Acquire) {
            assert!(
                Instant::now() <= settle_deadline,
                "helper did not settle in time"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        let remaining = wait_limit.saturating_sub(pending.started.elapsed());
        if !remaining.is_zero() {
            std::thread::sleep(remaining + Duration::from_millis(5));
        }
        let waited = Instant::now();
        assert_eq!(finish(pending, wait_limit), "ready");
        assert!(waited.elapsed() < Duration::from_millis(50));
    }

    #[test]
    fn marker_follows_drivers_and_cache_dir() {
        let pipelines = pipeline_fingerprint(&pipeline_specs(true));
        let drivers = "intel_icd.json 1.4.354 libvulkan_intel.so 1";
        let base = marker_name(&pipelines, drivers, None);
        assert_eq!(base, marker_name(&pipelines, drivers, None));
        assert_ne!(
            base,
            marker_name(
                &pipelines,
                "intel_icd.json 1.4.354 libvulkan_intel.so 2",
                None
            )
        );
        assert_ne!(
            base,
            marker_name(&pipelines, drivers, Some(std::ffi::OsStr::new("/x")))
        );
    }

    /// Any change to the pipeline state gives a new marker, so a spec edit
    /// re-warms without a hand-bumped version.
    #[test]
    fn marker_follows_pipeline_state() {
        let drivers = "intel_icd.json 1.4.354 libvulkan_intel.so 1";
        let marker = |specs: &[Spec]| marker_name(&pipeline_fingerprint(specs), drivers, None);
        let base = marker(&pipeline_specs(true));
        assert_eq!(base, marker(&pipeline_specs(true)));
        type SpecEdit<'a> = (&'a str, &'a dyn Fn(&mut Spec));
        let edits: [SpecEdit; 6] = [
            ("depth write", &|s| {
                s.depth_write_enabled = !s.depth_write_enabled
            }),
            ("blend", &|s| {
                s.blend = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING)
            }),
            ("write mask", &|s| s.write_mask = wgpu::ColorWrites::COLOR),
            ("data layout", &|s| s.data_layout = DataLayout::Surfaces),
            ("texture", &|s| s.texture = !s.texture),
            ("fragment", &|s| s.fragment = "fs_shadow"),
        ];
        for (what, edit) in edits {
            let mut specs = pipeline_specs(true);
            edit(&mut specs[0]);
            assert_ne!(base, marker(&specs), "{what} change kept the marker");
        }
        let mut specs = pipeline_specs(true);
        specs.pop();
        assert_ne!(base, marker(&specs), "dropped pipeline kept the marker");
        // Layout and depth state come from the same tables the device uses.
        let fingerprint = pipeline_fingerprint(&pipeline_specs(true));
        for needle in [
            "Depth32Float",
            "Greater",
            "TriangleStrip",
            "path_tiles_layout",
            "Bgra8Unorm",
        ] {
            assert!(fingerprint.contains(needle), "fingerprint lacks {needle}");
        }
    }

    #[test]
    fn libraries_resolve_like_the_loader() {
        let manifest = std::path::Path::new("/usr/share/vulkan/icd.d/x.json");
        assert_eq!(
            locate_library(manifest, "/opt/lib/x.so"),
            Some("/opt/lib/x.so".into())
        );
        assert_eq!(
            locate_library(manifest, "../../lib/x.so"),
            Some("/usr/share/vulkan/icd.d/../../lib/x.so".into())
        );
        assert_eq!(locate_library(manifest, "no-such-driver-3563.so"), None);
    }
}
