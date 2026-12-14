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
//! Scope: on by default only where the cache reuse was measured, a single
//! Intel GPU on Mesa's ANV driver (idunn, Iris Xe, Wayland): GPUI picks that
//! Vulkan adapter and a BGRA surface there, and `window_platform_create`
//! drops to the warm time, which shows that its pipelines hit. ANV's key
//! does not include the blend state (measured), so the Wayland renderer's
//! premultiplied pipelines and its later straight-alpha rebuild both hit.
//! `OKILUM_GPU_WARMUP=1` enables any single hardware Vulkan adapter,
//! `OKILUM_GPU_WARMUP=0` disables it.
//!
//! `gpu_warmup/*.wgsl` are byte-identical copies of gpui-pre-wgpu 0.3.3's
//! shaders (Apache-2.0, Zed Industries). The cache key covers the compiled
//! SPIR-V, so a copy that drifts on a GPUI upgrade only loses the gain;
//! `shaders_match_gpui` fails when it does.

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

/// Longest the first window waits, counted from the helper's start. A cold
/// warm-up measured 67–127 ms on Iris Xe (helper start included).
const WAIT_LIMIT: Duration = Duration::from_millis(150);

/// The helper gives up on its own after this, should the app not reap it.
const CHILD_DEADLINE: Duration = Duration::from_secs(10);

/// The surface format GPUI prefers and Mesa's Vulkan drivers offer.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

const INTEL: u32 = 0x8086;
const ANV: &str = "Intel open-source Mesa driver";

struct Pending {
    done: mpsc::Receiver<()>,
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
    // After `exec`, not in `pre_exec`: helpers are spawned from a worker
    // thread; parent-death must track the process, not that thread exiting.
    // SAFETY: `prctl` on the calling process.
    unsafe {
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
    }
    // No core dump: writing one for this binary keeps a crashed helper (and
    // the waiting window) alive until the limit. `execve` resets this flag,
    // so the helper sets it itself.
    // SAFETY: plain `prctl` on the calling process.
    unsafe {
        libc::prctl(libc::PR_SET_DUMPABLE, 0);
    }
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

/// Start the helper. Call once, before GPUI initializes.
pub fn start(trace: TraceEventSink) {
    let env = |name: &str| std::env::var_os(name);
    let reason = disabled_reason(env).or_else(|| {
        let forced = env("OKILUM_GPU_WARMUP").is_some_and(|value| value == "1");
        (!forced && !only_intel_gpus(drm_vendors())).then_some("not a single Intel GPU")
    });
    if let Some(reason) = reason {
        trace(
            "gpu_pipeline_warmup",
            serde_json::json!({ "outcome": "off", "reason": reason }),
        );
        return;
    }
    // Warm already: no helper, no Vulkan, no wait.
    if marker_path().is_some_and(|marker| marker.exists()) {
        trace("gpu_pipeline_warmup", skipped("already warm"));
        return;
    }
    // `/proc/self/exe` pins this process's own image: a package update that
    // replaces the installed file cannot make the helper a different build.
    let mut command = Command::new("/proc/self/exe");
    command
        .arg(CHILD_FLAG)
        .env(PARENT_ENV, std::process::id().to_string());
    let pending = supervise(command, trace, Duration::ZERO);
    *PENDING.lock().unwrap_or_else(|error| error.into_inner()) = Some(pending);
}

/// Start the helper on a background thread so `Command::spawn()` (which waits
/// for the child's `exec` on Linux) cannot stall startup. Its one stdout line
/// (or its end) releases the waiter; a supervisor thread reaps it and logs.
/// `exec_delay` runs in the child's `pre_exec` hook (tests only: simulates a
/// slow executable load).
fn supervise(mut command: Command, trace: TraceEventSink, exec_delay: Duration) -> Pending {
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

    fn release_waiter(release: &Arc<Mutex<Option<mpsc::SyncSender<()>>>>) {
        if let Some(send) = release
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
        {
            let _ = send.send(());
        }
    }

    std::thread::Builder::new()
        .name("gpu-warmup-spawn".into())
        .spawn(move || {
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
                            release_waiter(&supervise_release);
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
                            let mut details = serde_json::from_str(line.trim()).unwrap_or_else(
                                |_| {
                                    serde_json::json!({ "outcome": "failed", "error": "no helper report" })
                                },
                            );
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
                    spawn_settled.store(true, Ordering::Release);
                    trace(
                        "gpu_pipeline_warmup",
                        serde_json::json!({ "outcome": "failed", "error": error.to_string() }),
                    );
                }
            }
        })
        .expect("gpu-warmup-spawn thread");
    Pending {
        done,
        child,
        aborted,
        #[cfg(test)]
        settled,
        started,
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
    if pending.done.try_recv().is_ok() {
        return "ready";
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
            Ok(()) => return "ready",
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {}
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

fn skipped(reason: &str) -> serde_json::Value {
    serde_json::json!({ "outcome": "skipped", "reason": reason })
}

/// Everything that decides whether Mesa's cache already holds the result.
fn marker_name(drivers: &str, mesa_cache: Option<&std::ffi::OsStr>) -> String {
    let mut hash = Sha256::new();
    for part in [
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

/// Where this driver set's marker lives, or would.
fn marker_path() -> Option<std::path::PathBuf> {
    marker_dir().map(|dir| {
        dir.join(marker_name(
            &vulkan_drivers(),
            std::env::var_os("MESA_SHADER_CACHE_DIR").as_deref(),
        ))
    })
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
    let marker = marker_path();
    if marker.as_ref().is_some_and(|marker| marker.exists()) {
        return skipped("already warm");
    }
    let built = match build(adapter) {
        Ok(built) => built,
        Err(error) => return serde_json::json!({ "outcome": "failed", "error": error }),
    };
    // Every pipeline compiled and the device is gone. Markers of other
    // drivers or cache directories stay: another instance may use them.
    if let Some(marker) = marker {
        if marker
            .parent()
            .is_some_and(|dir| std::fs::create_dir_all(dir).is_ok())
        {
            let _ = std::fs::write(&marker, b"");
        }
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

/// The device, bind group layouts and pipelines of gpui-pre-wgpu 0.3.3
/// (`WgpuContext::create_device`, `WgpuRenderer::create_bind_group_layouts`,
/// `WgpuRenderer::create_pipelines`) for the storage-buffer path. `Ok` only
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
        }),
    )
    .map_err(|error| error.to_string())?;
    let device_error: Arc<Mutex<Option<String>>> = Arc::default();
    let recorded = Arc::clone(&device_error);
    device.on_uncaptured_error(Arc::new(move |error| {
        recorded
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_or_insert_with(|| error.to_string());
    }));
    let device_ms = started.elapsed().as_secs_f64() * 1000.;
    let path_sample_count = [4, 2, 1]
        .into_iter()
        .find(|&count| {
            adapter
                .get_texture_format_features(FORMAT)
                .flags
                .sample_count_supported(count)
        })
        .unwrap_or(1);
    let layouts = Layouts::new(&device);
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("gpui_shaders"),
        source: wgpu::ShaderSource::Wgsl(SHADERS.into()),
    });
    let subpixel_module = dual_source_blending.then(|| {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_subpixel_shaders"),
            source: wgpu::ShaderSource::Wgsl(SUBPIXEL_SHADERS.into()),
        })
    });
    let specs = pipeline_specs(path_sample_count, dual_source_blending);
    let created = std::thread::scope(|scope| {
        let threads: Vec<_> = specs
            .iter()
            .map(|spec| {
                let (device, layouts) = (&device, &layouts);
                let module = match (spec.subpixel, &subpixel_module) {
                    (true, Some(subpixel)) => subpixel,
                    _ => &module,
                };
                std::thread::Builder::new()
                    .name("gpu-warmup-pipeline".into())
                    .spawn_scoped(scope, move || {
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
    });
    if created != specs.len() {
        return Err(format!("{created} of {} pipelines compiled", specs.len()));
    }
    if let Some(error) = device_error
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    {
        return Err(error);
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
    texture: wgpu::BindGroupLayout,
    surfaces: wgpu::BindGroupLayout,
}

/// Sizes of gpui-pre-wgpu's `GlobalParams`, `GammaParams` and `SurfaceParams`.
const GLOBAL_PARAMS_SIZE: u64 = 16;
const GAMMA_PARAMS_SIZE: u64 = 32;
const SURFACE_PARAMS_SIZE: u64 = 32;

impl Layouts {
    fn new(device: &wgpu::Device) -> Self {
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
        let layout = |label, entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        Self {
            globals: layout(
                "globals_layout",
                &[
                    uniform(0, Stages::VERTEX_FRAGMENT, GLOBAL_PARAMS_SIZE),
                    uniform(1, Stages::FRAGMENT, GAMMA_PARAMS_SIZE),
                ],
            ),
            instances: layout(
                "instances_layout",
                &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: Stages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            ),
            texture: layout(
                "texture_layout",
                &[
                    texture(0, Stages::VERTEX_FRAGMENT),
                    sampler(1, Stages::VERTEX_FRAGMENT),
                ],
            ),
            surfaces: layout(
                "surfaces_layout",
                &[
                    uniform(0, Stages::VERTEX_FRAGMENT, SURFACE_PARAMS_SIZE),
                    texture(1, Stages::FRAGMENT),
                    texture(2, Stages::FRAGMENT),
                    sampler(3, Stages::FRAGMENT),
                ],
            ),
        }
    }
}

#[derive(Debug)]
struct Spec {
    name: &'static str,
    vertex: &'static str,
    fragment: &'static str,
    surfaces: bool,
    texture: bool,
    triangle_list: bool,
    blend: wgpu::BlendState,
    write_mask: wgpu::ColorWrites,
    sample_count: u32,
    subpixel: bool,
}

fn pipeline_specs(path_sample_count: u32, dual_source_blending: bool) -> Vec<Spec> {
    let add = wgpu::BlendOperation::Add;
    let paths_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: add,
        },
    };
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
        surfaces: false,
        texture,
        triangle_list: false,
        // An opaque window's blend; the key does not depend on it.
        blend: wgpu::BlendState::ALPHA_BLENDING,
        write_mask: wgpu::ColorWrites::ALL,
        sample_count: 1,
        subpixel: false,
    };
    let mut specs = vec![
        spec("quads", "vs_quad", "fs_quad", false),
        spec("shadows", "vs_shadow", "fs_shadow", false),
        Spec {
            triangle_list: true,
            blend: wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            sample_count: path_sample_count,
            ..spec(
                "path_rasterization",
                "vs_path_rasterization",
                "fs_path_rasterization",
                false,
            )
        },
        Spec {
            blend: paths_blend,
            ..spec("paths", "vs_path", "fs_path", true)
        },
        spec("underlines", "vs_underline", "fs_underline", false),
        spec("mono_sprites", "vs_mono_sprite", "fs_mono_sprite", true),
        spec("poly_sprites", "vs_poly_sprite", "fs_poly_sprite", true),
        Spec {
            surfaces: true,
            ..spec("surfaces", "vs_surface", "fs_surface", false)
        },
    ];
    if dual_source_blending {
        specs.push(Spec {
            blend: subpixel_blend,
            write_mask: wgpu::ColorWrites::COLOR,
            subpixel: true,
            ..spec(
                "subpixel_sprites",
                "vs_subpixel_sprite",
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
    let data = if spec.surfaces {
        &layouts.surfaces
    } else {
        &layouts.instances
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
                blend: Some(spec.blend),
                write_mask: spec.write_mask,
            })],
            compilation_options: wgpu::PipelineCompilationOptions::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: if spec.triangle_list {
                wgpu::PrimitiveTopology::TriangleList
            } else {
                wgpu::PrimitiveTopology::TriangleStrip
            },
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            unclipped_depth: false,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState {
            count: spec.sample_count,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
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
            .filter(|entry| entry.contains("\nname = \"gpui-pre-wgpu\"\n"))
            .collect();
        assert_eq!(entries.len(), 1, "one gpui-pre-wgpu in Cargo.lock");
        assert!(
            entries[0]
                .contains("\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"),
            "gpui-pre-wgpu no longer comes from crates.io; locate its source here"
        );
        let version = entries[0]
            .lines()
            .find_map(|line| line.strip_prefix("version = \""))
            .and_then(|rest| rest.strip_suffix('"'))
            .expect("gpui-pre-wgpu version in Cargo.lock");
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
                let src = index.join(format!("gpui-pre-wgpu-{version}")).join("src");
                src.join("shaders.wgsl").is_file().then_some(src)
            })
            .collect();
        assert!(
            !found.is_empty(),
            "gpui-pre-wgpu {version} source not under {}",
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
        for spec in pipeline_specs(4, true) {
            for needle in [spec.name, spec.vertex, spec.fragment] {
                assert!(
                    renderer.contains(&format!("\"{needle}\"")),
                    "gpui-pre-wgpu no longer builds {needle}"
                );
            }
        }
        assert_eq!(
            renderer.matches("create_pipeline(\n").count(),
            pipeline_specs(4, true).len(),
            "gpui-pre-wgpu builds a different set of pipelines"
        );
    }

    #[test]
    fn specs_follow_dual_source_blending() {
        let names = |dual| -> Vec<_> {
            pipeline_specs(4, dual)
                .into_iter()
                .map(|spec| spec.name)
                .collect()
        };
        assert_eq!(names(false).len(), 8);
        assert_eq!(names(true).len(), 9);
        assert!(names(true).contains(&"subpixel_sprites"));
        let specs = pipeline_specs(2, false);
        let path = specs
            .iter()
            .find(|spec| spec.name == "path_rasterization")
            .unwrap();
        assert_eq!((path.sample_count, path.triangle_list), (2, true));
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
        (supervise(command, trace, delay), state)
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

    /// A helper that dies natively releases the window at once.
    #[test]
    fn crashed_helper_releases_the_window() {
        let session = SuperviseSession::start();
        let started = Instant::now();
        assert_eq!(
            finish(pending(&session, "kill -SEGV $$").0, Duration::from_secs(5)),
            "ready"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn finished_helper_releases_the_window() {
        let session = SuperviseSession::start();
        let (pending, _state) = pending(&session, "echo '{\"outcome\":\"built\"}'; sleep 30");
        assert_eq!(finish(pending, Duration::from_secs(5)), "ready");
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
        let base = marker_name("intel_icd.json 1.4.354 libvulkan_intel.so 1", None);
        assert_eq!(
            base,
            marker_name("intel_icd.json 1.4.354 libvulkan_intel.so 1", None)
        );
        assert_ne!(
            base,
            marker_name("intel_icd.json 1.4.354 libvulkan_intel.so 2", None)
        );
        assert_ne!(
            base,
            marker_name(
                "intel_icd.json 1.4.354 libvulkan_intel.so 1",
                Some(std::ffi::OsStr::new("/x"))
            )
        );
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
