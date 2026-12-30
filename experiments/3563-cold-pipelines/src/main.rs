//! #3563 experiment: cost of building GPUI's render pipelines on a cold vs warm
//! Mesa shader cache, serially (as gpui-pre-wgpu does) or one thread per
//! pipeline. Headless: no surface, no window.
//!
//! usage: cold-pipelines-3563 <serial|parallel|warm-then-serial> [format]
//! Prints one JSON line with millisecond timings.
use std::time::Instant;

const SHADERS: &str = concat!(
    include_str!("shaders/shaders.wgsl"),
    include_str!("shaders/shaders_storage.wgsl"),
);
const SUBPIXEL: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders/shaders.wgsl"),
    include_str!("shaders/shaders_storage.wgsl"),
    include_str!("shaders/shaders_subpixel.wgsl"),
);

struct Layouts {
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    surfaces: wgpu::BindGroupLayout,
}

fn ubo(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: vis,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}
fn tex(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: vis,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}
fn smp(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: vis,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

fn layouts(device: &wgpu::Device) -> Layouts {
    use wgpu::ShaderStages as S;
    let mk = |entries: &[wgpu::BindGroupLayoutEntry]| {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries })
    };
    Layouts {
        globals: mk(&[ubo(0, S::VERTEX_FRAGMENT), ubo(1, S::FRAGMENT)]),
        instances: mk(&[wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: S::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Storage { read_only: true },
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        }]),
        texture: mk(&[tex(0, S::VERTEX_FRAGMENT), smp(1, S::VERTEX_FRAGMENT)]),
        surfaces: mk(&[ubo(0, S::VERTEX_FRAGMENT), tex(1, S::FRAGMENT), tex(2, S::FRAGMENT), smp(3, S::FRAGMENT)]),
    }
}

#[derive(Clone, Copy)]
enum Data {
    Instances,
    Surfaces,
}

struct Spec {
    name: &'static str,
    vs: &'static str,
    fs: &'static str,
    data: Data,
    texture: bool,
    list: bool,
    blend: wgpu::BlendState,
    mask: wgpu::ColorWrites,
    samples: u32,
    subpixel: bool,
}

fn specs(path_samples: u32, dual: bool) -> Vec<Spec> {
    let alpha = if std::env::var("BLEND").as_deref() == Ok("premul") { wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING } else { wgpu::BlendState::ALPHA_BLENDING };
    let pre = wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING;
    let paths_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let sub_blend = wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::Src1,
            dst_factor: wgpu::BlendFactor::OneMinusSrc1,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
            operation: wgpu::BlendOperation::Add,
        },
    };
    let s = |name, vs, fs, data, texture, list, blend, samples| Spec {
        name,
        vs,
        fs,
        data,
        texture,
        list,
        blend,
        mask: wgpu::ColorWrites::ALL,
        samples,
        subpixel: false,
    };
    let mut v = vec![
        s("quads", "vs_quad", "fs_quad", Data::Instances, false, false, alpha, 1),
        s("shadows", "vs_shadow", "fs_shadow", Data::Instances, false, false, alpha, 1),
        s("path_rasterization", "vs_path_rasterization", "fs_path_rasterization", Data::Instances, false, true, pre, path_samples),
        s("paths", "vs_path", "fs_path", Data::Instances, true, false, paths_blend, 1),
        s("underlines", "vs_underline", "fs_underline", Data::Instances, false, false, alpha, 1),
        s("mono_sprites", "vs_mono_sprite", "fs_mono_sprite", Data::Instances, true, false, alpha, 1),
        s("poly_sprites", "vs_poly_sprite", "fs_poly_sprite", Data::Instances, true, false, alpha, 1),
        s("surfaces", "vs_surface", "fs_surface", Data::Surfaces, false, false, alpha, 1),
    ];
    if dual {
        let mut sp = s("subpixel_sprites", "vs_subpixel_sprite", "fs_subpixel_sprite", Data::Instances, true, false, sub_blend, 1);
        sp.mask = wgpu::ColorWrites::COLOR;
        sp.subpixel = true;
        v.push(sp);
    }
    v
}

struct Gpu {
    device: wgpu::Device,
    _queue: wgpu::Queue,
    dual: bool,
    path_samples: u32,
    device_ms: f64,
}

fn gpu(format: wgpu::TextureFormat) -> Gpu {
    let t = Instant::now();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::None,
        force_fallback_adapter: false,
        compatible_surface: None,
    }))
    .expect("adapter");
    let dual = adapter.features().contains(wgpu::Features::DUAL_SOURCE_BLENDING);
    let path_samples = [4, 2, 1]
        .into_iter()
        .find(|&n| adapter.get_texture_format_features(format).flags.sample_count_supported(n))
        .unwrap_or(1);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("gpui_device"),
        required_features: if dual { wgpu::Features::DUAL_SOURCE_BLENDING } else { wgpu::Features::empty() },
        required_limits: wgpu::Limits::downlevel_defaults()
            .using_resolution(adapter.limits())
            .using_alignment(adapter.limits()),
        memory_hints: wgpu::MemoryHints::MemoryUsage,
        trace: wgpu::Trace::Off,
        experimental_features: wgpu::ExperimentalFeatures::disabled(),
    }))
    .expect("device");
    eprintln!("adapter {:?}", adapter.get_info());
    Gpu { device, _queue: queue, dual, path_samples, device_ms: t.elapsed().as_secs_f64() * 1e3 }
}

fn build(g: &Gpu, format: wgpu::TextureFormat, parallel: bool) -> (f64, f64) {
    let t = Instant::now();
    let device = &g.device;
    let l = layouts(device);
    let main = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("gpui_shaders"),
        source: wgpu::ShaderSource::Wgsl(SHADERS.into()),
    });
    let sub = g.dual.then(|| {
        device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_subpixel_shaders"),
            source: wgpu::ShaderSource::Wgsl(SUBPIXEL.into()),
        })
    });
    let modules_ms = t.elapsed().as_secs_f64() * 1e3;
    let one = |s: &Spec| {
        let data = match s.data {
            Data::Instances => &l.instances,
            Data::Surfaces => &l.surfaces,
        };
        let mut bgl = vec![Some(&l.globals), Some(data)];
        if s.texture {
            bgl.push(Some(&l.texture));
        }
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &bgl,
            immediate_size: 0,
        });
        let module = if s.subpixel { sub.as_ref().unwrap() } else { &main };
        let targets = [Some(wgpu::ColorTargetState { format, blend: Some(s.blend), write_mask: s.mask })];
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(s.name),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module,
                entry_point: Some(s.vs),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module,
                entry_point: Some(s.fs),
                targets: &targets,
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: if s.list { wgpu::PrimitiveTopology::TriangleList } else { wgpu::PrimitiveTopology::TriangleStrip },
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState { count: s.samples, mask: !0, alpha_to_coverage_enabled: false },
            multiview_mask: None,
            cache: None,
        })
    };
    let all = specs(g.path_samples, g.dual);
    if parallel {
        std::thread::scope(|scope| {
            let hs: Vec<_> = all.iter().map(|s| scope.spawn(|| one(s))).collect();
            for h in hs {
                h.join().unwrap();
            }
        });
    } else {
        for s in &all {
            one(s);
        }
    }
    (modules_ms, t.elapsed().as_secs_f64() * 1e3)
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "serial".into());
    let format = match std::env::args().nth(2).as_deref() {
        Some("rgba") => wgpu::TextureFormat::Rgba8Unorm,
        _ => wgpu::TextureFormat::Bgra8Unorm,
    };
    let t0 = Instant::now();
    match mode.as_str() {
        "serial" | "parallel" => {
            let g = gpu(format);
            let (m, p) = build(&g, format, mode == "parallel");
            println!(
                "{{\"mode\":\"{mode}\",\"device_ms\":{:.1},\"modules_ms\":{m:.1},\"pipelines_ms\":{p:.1},\"total_ms\":{:.1}}}",
                g.device_ms,
                t0.elapsed().as_secs_f64() * 1e3
            );
        }
        "warm-then-serial" => {
            // Parallel build on one device, drop it, then the serial build on a
            // fresh device (stand-in for the renderer) in the same process.
            let g = gpu(format);
            let (_, warm) = build(&g, format, true);
            let wd = g.device_ms;
            drop(g);
            let warm_total = t0.elapsed().as_secs_f64() * 1e3;
            let g2 = gpu(format);
            let (_, p) = build(&g2, format, false);
            println!(
                "{{\"mode\":\"{mode}\",\"warm_device_ms\":{wd:.1},\"warm_pipelines_ms\":{warm:.1},\"warm_total_ms\":{warm_total:.1},\"device_ms\":{:.1},\"pipelines_ms\":{p:.1},\"total_ms\":{:.1}}}",
                g2.device_ms,
                t0.elapsed().as_secs_f64() * 1e3
            );
        }
        _ => panic!("mode"),
    }
}
