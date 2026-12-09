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
//! Here a throwaway Vulkan device compiles the same pipelines, one thread
//! each, while GPUI connects to the display. Dropping the device leaves the
//! results in Mesa's cache; the first window waits for that (bounded by
//! [`WAIT_LIMIT`]) and then finds every pipeline there. A marker in the cache
//! directory, keyed by the shaders and the driver, skips the work on later
//! launches.
//!
//! Scope: one non-software Vulkan adapter on a Mesa driver. Software
//! rasterizers (lavapipe), other drivers and multi-GPU machines keep the
//! previous path. `OKILUM_GPU_WARMUP=0` turns it off. The blend state is
//! not part of ANV's key (measured), so the Wayland renderer's later switch
//! from premultiplied to straight alpha also hits.
//!
//! `gpu_warmup/*.wgsl` are byte-identical copies of gpui-pre-wgpu 0.3.3's
//! shaders (Apache-2.0, Zed Industries). The cache key covers the compiled
//! SPIR-V, so a copy that drifts on a GPUI upgrade only loses the gain;
//! `shaders_match_gpui` fails when it does.

use std::sync::{Mutex, mpsc};
use std::time::{Duration, Instant};

use gpui_wgpu::wgpu;
use sha2::{Digest, Sha256};

use crate::reader_diagnostics::Trace;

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

/// Longest the first window waits, counted from the warm-up's start. A cold
/// warm-up measured 62–80 ms on Iris Xe; past the limit the window compiles
/// what is still missing itself, as before.
const WAIT_LIMIT: Duration = Duration::from_millis(150);

/// The surface format GPUI prefers and Mesa's Vulkan drivers offer.
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

struct Pending {
    done: mpsc::Receiver<()>,
    started: Instant,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

/// Start the warm-up on its own thread. Call once, before GPUI initializes.
pub(crate) fn start(trace: &Trace) {
    if let Some(reason) = disabled_reason(|name| std::env::var_os(name)) {
        trace.event(
            "gpu_pipeline_warmup",
            serde_json::json!({ "outcome": "off", "reason": reason }),
        );
        return;
    }
    let (send, done) = mpsc::channel();
    let thread_trace = trace.clone();
    let started = Instant::now();
    let spawned = std::thread::Builder::new()
        .name("gpu-warmup".into())
        .spawn(move || {
            let mut details = warm(send);
            details["duration_ms"] = (started.elapsed().as_secs_f64() * 1000.).into();
            thread_trace.event("gpu_pipeline_warmup", details);
        });
    if spawned.is_ok() {
        *PENDING.lock().unwrap_or_else(|error| error.into_inner()) =
            Some(Pending { done, started });
    }
}

/// Before the first window's renderer exists: let a running warm-up finish.
pub(crate) fn wait(trace: Option<&Trace>) {
    let Some(pending) = PENDING
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
    else {
        return;
    };
    let waiting = Instant::now();
    let limit = WAIT_LIMIT.saturating_sub(pending.started.elapsed());
    let outcome = match pending.done.recv_timeout(limit) {
        Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => "ready",
        Err(mpsc::RecvTimeoutError::Timeout) => "timeout",
    };
    if let Some(trace) = trace {
        trace.event(
            "gpu_pipeline_warmup_wait",
            serde_json::json!({
                "outcome": outcome,
                "waited_ms": waiting.elapsed().as_secs_f64() * 1000.,
            }),
        );
    }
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
        // Nothing would survive the throwaway device.
        Some("MESA_SHADER_CACHE_DISABLE")
    } else if env("ZED_DEVICE_ID").is_some() {
        // GPUI picks a user-chosen adapter; leave that path untouched.
        Some("ZED_DEVICE_ID")
    } else {
        None
    }
}

fn skipped(reason: &str) -> serde_json::Value {
    serde_json::json!({ "outcome": "skipped", "reason": reason })
}

/// Everything that decides whether Mesa's cache already holds the result.
fn marker_name(adapter: &wgpu::AdapterInfo, mesa_cache: Option<&std::ffi::OsStr>) -> String {
    let mut hash = Sha256::new();
    for part in [
        SHADERS.as_bytes(),
        SUBPIXEL_SHADERS.as_bytes(),
        adapter.driver.as_bytes(),
        adapter.driver_info.as_bytes(),
        &adapter.vendor.to_le_bytes(),
        &adapter.device.to_le_bytes(),
        mesa_cache.map_or(&[][..], |dir| dir.as_encoded_bytes()),
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part);
    }
    format!("{:x}", hash.finalize())[..32].to_owned()
}

fn marker_dir() -> Option<std::path::PathBuf> {
    crate::reader_open::cache_base()
        .ok()
        .map(|base| base.join("okilum").join("gpu-pipelines"))
}

fn warm(done: mpsc::Sender<()>) -> serde_json::Value {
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
    if !format!("{} {}", info.driver, info.driver_info).contains("Mesa") {
        return skipped("not a Mesa driver");
    }
    let dir = marker_dir();
    let marker = dir.as_ref().map(|dir| {
        dir.join(marker_name(
            &info,
            std::env::var_os("MESA_SHADER_CACHE_DIR").as_deref(),
        ))
    });
    if marker.as_ref().is_some_and(|marker| marker.exists()) {
        return skipped("already warm");
    }
    let built = match build(adapter) {
        Ok(built) => built,
        Err(error) => return serde_json::json!({ "outcome": "failed", "error": error }),
    };
    // The device is gone: Mesa has written the pipelines to its cache.
    let _ = done.send(());
    if let (Some(dir), Some(marker)) = (dir, marker) {
        if std::fs::create_dir_all(&dir).is_ok() {
            // Markers of earlier shaders or drivers are stale.
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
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
/// `WgpuRenderer::create_pipelines`) for the storage-buffer path.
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
    std::thread::scope(|scope| {
        for spec in &specs {
            let (device, layouts) = (&device, &layouts);
            let module = match (spec.subpixel, &subpixel_module) {
                (true, Some(subpixel)) => subpixel,
                _ => &module,
            };
            let _ = std::thread::Builder::new()
                .name("gpu-warmup-pipeline".into())
                .spawn_scoped(scope, move || {
                    create_pipeline(device, layouts, module, spec);
                });
        }
    });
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
    use super::*;

    /// The copies must equal the shaders of the gpui-pre-wgpu in the build
    /// graph, or the warm-up compiles pipelines no window will ask for.
    #[test]
    fn shaders_match_gpui() {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
        let output = std::process::Command::new(cargo)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--offline",
                "--manifest-path",
            ])
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
            .output()
            .expect("run cargo metadata");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let manifests: Vec<_> = metadata["packages"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|package| package["name"] == "gpui-pre-wgpu")
            .map(|package| package["manifest_path"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(manifests.len(), 1, "one gpui-pre-wgpu: {manifests:?}");
        let source = std::path::Path::new(&manifests[0])
            .parent()
            .unwrap()
            .join("src");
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
            disabled_reason(env(&[("ZED_DEVICE_ID", "0x9a49")])),
            Some("ZED_DEVICE_ID")
        );
    }

    #[test]
    fn marker_follows_driver_and_cache_dir() {
        let info = |driver_info: &str| wgpu::AdapterInfo {
            name: "Intel(R) Iris(R) Xe Graphics (TGL GT2)".into(),
            vendor: 0x8086,
            device: 0x9a49,
            device_type: wgpu::DeviceType::IntegratedGpu,
            device_pci_bus_id: String::new(),
            driver: "Intel open-source Mesa driver".into(),
            driver_info: driver_info.into(),
            backend: wgpu::Backend::Vulkan,
            subgroup_min_size: 8,
            subgroup_max_size: 32,
            transient_saves_memory: false,
        };
        let base = marker_name(&info("Mesa 26.2.5"), None);
        assert_eq!(base, marker_name(&info("Mesa 26.2.5"), None));
        assert_ne!(base, marker_name(&info("Mesa 26.3.0"), None));
        assert_ne!(
            base,
            marker_name(&info("Mesa 26.2.5"), Some(std::ffi::OsStr::new("/x")))
        );
    }
}
