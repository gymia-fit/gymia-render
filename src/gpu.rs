//! GPU backend (wgpu: Vulkan, Metal, DX12) for `model` nodes. It runs the same
//! passes and shading as the CPU path (src/model.wgsl mirrors model.rs) and returns
//! the same premultiplied pixmap, which tiny-skia then composites.
//!
//! `GYMIA_RENDER_GPU` (or `--gpu`): `auto` (default) uses a hardware GPU when there
//! is one and the CPU otherwise; `on` also accepts software adapters; `off` never
//! touches the GPU. Any GPU error switches the rest of the run to the CPU.

use crate::ibl::Env;
use crate::model::{shadow_frame, Prepared, Scene, DISK, SKY_MAP, SKY_TAN_HALF, SUN_MAP};
use anyhow::{anyhow, bail, Result};
use bytemuck::{Pod, Zeroable};
use resvg::tiny_skia::{IntSize, Pixmap};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use wgpu::util::DeviceExt;

const MAX_SUNS: usize = 8;
const MAX_POINTS: usize = 8;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Default)]
struct SunU {
    l: [f32; 4],
    e: [f32; 4],
    u: [f32; 4],
    v: [f32; 4],
    d: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    cam: [f32; 4],
    cam2: [f32; 4],
    center: [f32; 4],
    envp: [f32; 4],
    floor: [f32; 4],
    rim: [f32; 4],
    counts: [u32; 4],
    sh: [[f32; 4]; 9],
    kernel: [[f32; 4]; 12],
    disk: [[f32; 4]; 16],
    suns: [SunU; MAX_SUNS],
    points: [[f32; 4]; 16],
    sky: SunU,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ShadowU {
    u: [f32; 4],
    v: [f32; 4],
    l: [f32; 4],
    r: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Vertex {
    pos: [f32; 3],
    nrm: [f32; 3],
    mat: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MaterialU {
    base: [f32; 4],
    re: [f32; 4],
}

/// Render targets for one output size.
struct Targets {
    key: (u32, u32, u32),
    nrm: wgpu::TextureView,
    vz: wgpu::TextureView,
    depth: wgpu::TextureView,
    lit: wgpu::TextureView,
    out: wgpu::Texture,
    out_view: wgpu::TextureView,
    readback: wgpu::Buffer,
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    shadow_pipe: wgpu::RenderPipeline,
    shadow_bgl: wgpu::BindGroupLayout,
    gbuf_pipe: wgpu::RenderPipeline,
    gbuf_bgl: wgpu::BindGroupLayout,
    light_pipe: wgpu::RenderPipeline,
    light_bgl: wgpu::BindGroupLayout,
    down_pipe: wgpu::RenderPipeline,
    down_bgl: wgpu::BindGroupLayout,
    env_samp: wgpu::Sampler,
    envs: HashMap<usize, (Arc<Env>, Vec<wgpu::TextureView>)>,
    targets: Option<Targets>,
    shadows: Option<(u32, wgpu::Texture)>,
    sky: wgpu::Texture,
}

static GPU: OnceLock<Option<Mutex<Gpu>>> = OnceLock::new();
static DISABLED: AtomicBool = AtomicBool::new(false);

fn mode() -> String {
    std::env::var("GYMIA_RENDER_GPU").unwrap_or_else(|_| "auto".into()).to_ascii_lowercase()
}

/// The shared GPU, if enabled and available.
pub fn get() -> Option<&'static Mutex<Gpu>> {
    if DISABLED.load(Ordering::Relaxed) {
        return None;
    }
    GPU.get_or_init(|| match init() {
        Ok(g) => Some(Mutex::new(g)),
        Err(e) => {
            if mode() == "on" {
                eprintln!("gpu: unavailable ({e:#}); using the CPU");
            }
            None
        }
    })
    .as_ref()
}

/// Stop using the GPU for the rest of the run.
pub fn disable(e: &anyhow::Error) {
    if !DISABLED.swap(true, Ordering::Relaxed) {
        eprintln!("gpu: {e:#}; falling back to the CPU");
    }
}

fn init() -> Result<Gpu> {
    let mode = mode();
    if matches!(mode.as_str(), "off" | "0" | "false" | "no" | "cpu") {
        bail!("disabled");
    }
    let instance = {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle_from_env();
        desc.backends = wgpu::Backends::PRIMARY;
        wgpu::Instance::new(desc)
    };
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .map_err(|e| anyhow!("no adapter: {e}"))?;
    let info = adapter.get_info();
    if info.device_type == wgpu::DeviceType::Cpu && mode != "on" {
        bail!("only a software adapter ({})", info.name);
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("gymia-render"),
        required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
        ..Default::default()
    }))?;
    device.on_uncaptured_error(Arc::new(|e: wgpu::Error| {
        eprintln!("gpu error: {e}");
    }));
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let g = build(device, queue)?;
    if let Some(e) = pollster::block_on(scope.pop()) {
        bail!("pipeline setup: {e}");
    }
    eprintln!("gpu: {} ({:?})", info.name, info.backend);
    Ok(g)
}

fn tex_entry(binding: u32, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn uniform_entry(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: vis, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None }
}

fn build(device: wgpu::Device, queue: wgpu::Queue) -> Result<Gpu> {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("model.wgsl"), source: wgpu::ShaderSource::Wgsl(include_str!("model.wgsl").into()) });
    let layout = |bgl: &wgpu::BindGroupLayout| device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: None, bind_group_layouts: &[Some(bgl)], immediate_size: 0 });

    // Shadow pass: depth only, both faces.
    let shadow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[uniform_entry(20, wgpu::ShaderStages::VERTEX)] });
    let pos_only = [wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3],
    }];
    let shadow_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("shadow"),
        layout: Some(&layout(&shadow_bgl)),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_shadow"), compilation_options: Default::default(), buffers: &[Some(pos_only[0].clone())] },
        primitive: wgpu::PrimitiveState { cull_mode: None, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: None,
        multiview_mask: None,
        cache: None,
    });

    // G-buffer pass.
    let gbuf_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &[uniform_entry(21, wgpu::ShaderStages::VERTEX)] });
    let full_vertex = [wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Uint32],
    }];
    let gbuf_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("gbuffer"),
        layout: Some(&layout(&gbuf_bgl)),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_gbuf"), compilation_options: Default::default(), buffers: &[Some(full_vertex[0].clone())] },
        primitive: wgpu::PrimitiveState { front_face: wgpu::FrontFace::Ccw, cull_mode: Some(wgpu::Face::Back), ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_gbuf"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba16Float.into()), Some(wgpu::TextureFormat::R32Float.into())],
        }),
        multiview_mask: None,
        cache: None,
    });

    // Lighting pass.
    let mut entries = vec![
        uniform_entry(0, wgpu::ShaderStages::FRAGMENT),
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
            count: None,
        },
        tex_entry(2, false),
        tex_entry(3, false),
        wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2Array, multisampled: false },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 5,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
            count: None,
        },
    ];
    for b in 6..=12 {
        entries.push(tex_entry(b, true));
    }
    entries.push(wgpu::BindGroupLayoutEntry { binding: 13, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None });
    let light_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: None, entries: &entries });
    let light_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("light"),
        layout: Some(&layout(&light_bgl)),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_light"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba16Float.into())],
        }),
        multiview_mask: None,
        cache: None,
    });

    // Downsample pass.
    let down_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: None,
        entries: &[uniform_entry(22, wgpu::ShaderStages::FRAGMENT), tex_entry(23, false)],
    });
    let down_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("down"),
        layout: Some(&layout(&down_bgl)),
        vertex: wgpu::VertexState { module: &module, entry_point: Some("vs_full"), compilation_options: Default::default(), buffers: &[] },
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fs_down"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8Unorm.into())],
        }),
        multiview_mask: None,
        cache: None,
    });

    let env_samp = device.create_sampler(&wgpu::SamplerDescriptor {
        address_mode_u: wgpu::AddressMode::Repeat,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let sky = depth_texture(&device, SKY_MAP as u32, SKY_MAP as u32, 1, false);
    Ok(Gpu {
        device,
        queue,
        shadow_pipe,
        shadow_bgl,
        gbuf_pipe,
        gbuf_bgl,
        light_pipe,
        light_bgl,
        down_pipe,
        down_bgl,
        env_samp,
        envs: HashMap::new(),
        targets: None,
        shadows: None,
        sky,
    })
}

fn depth_texture(device: &wgpu::Device, w: u32, h: u32, layers: u32, array: bool) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("shadow"),
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: layers },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: Some(if array { wgpu::TextureViewDimension::D2Array } else { wgpu::TextureViewDimension::D2 }),
    })
}

fn color_texture(device: &wgpu::Device, w: u32, h: u32, format: wgpu::TextureFormat, extra: wgpu::TextureUsages) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | extra,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn v4(v: [f32; 3], w: f32) -> [f32; 4] {
    [v[0], v[1], v[2], w]
}

impl Gpu {
    fn env_views(&mut self, env: &Arc<Env>) -> Result<Vec<wgpu::TextureView>> {
        let key = Arc::as_ptr(env) as usize;
        if let Some((_, views)) = self.envs.get(&key) {
            return Ok(views.clone());
        }
        let levels = env.levels();
        if levels.len() != 7 {
            bail!("environment has {} levels; the shader expects 7", levels.len());
        }
        let mut views = vec![];
        for (_, map) in levels {
            let data: Vec<half::f16> = map.px.iter().flat_map(|p| [p[0], p[1], p[2], 1.0]).map(half::f16::from_f32).collect();
            let tex = self.device.create_texture_with_data(
                &self.queue,
                &wgpu::TextureDescriptor {
                    label: Some("env"),
                    size: wgpu::Extent3d { width: map.w as u32, height: map.h as u32, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba16Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                    texture_binding_view_dimension: None,
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                bytemuck::cast_slice(&data),
            );
            views.push(tex.create_view(&Default::default()));
        }
        // Keep the Arc so the pointer key stays unique while cached.
        self.envs.insert(key, (env.clone(), views.clone()));
        Ok(views)
    }

    fn ensure_targets(&mut self, dev_w: u32, dev_h: u32, ss: u32) {
        let key = (dev_w, dev_h, ss);
        if self.targets.as_ref().map(|t| t.key) != Some(key) {
            let (w, h) = (dev_w * ss, dev_h * ss);
            let d = &self.device;
            let nrm = color_texture(d, w, h, wgpu::TextureFormat::Rgba16Float, wgpu::TextureUsages::empty());
            let vz = color_texture(d, w, h, wgpu::TextureFormat::R32Float, wgpu::TextureUsages::empty());
            let depth = d.create_texture(&wgpu::TextureDescriptor {
                label: Some("depth"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let lit = color_texture(d, w, h, wgpu::TextureFormat::Rgba16Float, wgpu::TextureUsages::empty());
            let out = color_texture(d, dev_w, dev_h, wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureUsages::COPY_SRC);
            let padded_row = (dev_w * 4).div_ceil(256) * 256;
            let readback = d.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: (padded_row * dev_h) as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            self.targets = Some(Targets {
                key,
                nrm: nrm.create_view(&Default::default()),
                vz: vz.create_view(&Default::default()),
                depth: depth.create_view(&Default::default()),
                lit: lit.create_view(&Default::default()),
                out_view: out.create_view(&Default::default()),
                out,
                readback,
            });
        }
    }

    fn shadow_layers(&mut self, n: u32) -> wgpu::Texture {
        let n = n.max(1);
        if self.shadows.as_ref().map(|s| s.0) != Some(n) {
            self.shadows = Some((n, depth_texture(&self.device, SUN_MAP as u32, SUN_MAP as u32, n, true)));
        }
        self.shadows.as_ref().unwrap().1.clone()
    }

    pub fn render_model(&mut self, p: &Prepared) -> Result<Pixmap> {
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let r = self.render_inner(p);
        let err = pollster::block_on(scope.pop());
        match (r, err) {
            (_, Some(e)) => Err(anyhow!("{e}")),
            (r, None) => r,
        }
    }

    fn render_inner(&mut self, p: &Prepared) -> Result<Pixmap> {
        let scene: &Scene = &p.scene;
        let (dev_w, dev_h, ss) = (p.dev_w as u32, p.dev_h as u32, p.ss as u32);
        let (w, h) = (dev_w * ss, dev_h * ss);
        if scene.tris.is_empty() {
            return Pixmap::new(dev_w, dev_h).ok_or_else(|| anyhow!("model size"));
        }
        let t0 = std::time::Instant::now();
        // Shade only the model's screen box; everything else stays the clear colour.
        let [cx0, cy0, cx1, cy1] = p.crop().unwrap_or([0, 0, dev_w, dev_h]);
        if cx1 <= cx0 || cy1 <= cy0 {
            return Pixmap::new(dev_w, dev_h).ok_or_else(|| anyhow!("model size"));
        }
        let (cw, ch) = (cx1 - cx0, cy1 - cy0);
        let env_views = self.env_views(&p.env)?;
        self.ensure_targets(dev_w, dev_h, ss);

        // Geometry and materials.
        let verts: Vec<Vertex> = (0..scene.pos.len()).map(|i| Vertex { pos: scene.pos[i], nrm: scene.nrm[i], mat: 0 }).collect();
        let mut verts = verts;
        for (t, m) in scene.tris.iter().zip(&scene.tri_mat) {
            for &i in t {
                verts[i as usize].mat = *m as u32;
            }
        }
        let idx: Vec<u32> = scene.tris.iter().flatten().copied().collect();
        let mats: Vec<MaterialU> = scene
            .mats
            .iter()
            .map(|m| MaterialU { base: v4(m.base, m.metallic), re: [m.roughness, m.emissive[0], m.emissive[1], m.emissive[2]] })
            .collect();
        let d = &self.device.clone();
        let vbuf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&verts), usage: wgpu::BufferUsages::VERTEX });
        let ibuf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&idx), usage: wgpu::BufferUsages::INDEX });
        let mbuf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::cast_slice(&mats), usage: wgpu::BufferUsages::STORAGE });

        // Suns and their shadow maps.
        let mut g = Globals::zeroed();
        let mut shadow_jobs: Vec<(u32, ShadowU)> = vec![];
        let mut n_layers = 0u32;
        for (i, s) in p.suns.iter().take(MAX_SUNS).enumerate() {
            let mut su = SunU { l: v4(s.l, s.tan_half), e: v4(s.e, -1.0), ..Default::default() };
            if s.shadow {
                if let Some(fr) = shadow_frame(s.l, scene) {
                    let texel = fr.extent / SUN_MAP as f32;
                    su.e[3] = n_layers as f32;
                    su.u = v4(fr.u, fr.u0);
                    su.v = v4(fr.v, fr.v0);
                    su.d = [texel, fr.max_d, fr.min_d, SUN_MAP as f32];
                    shadow_jobs.push((n_layers, ShadowU { u: su.u, v: su.v, l: v4(s.l, fr.min_d), r: [fr.extent, fr.max_d, 0.0, 0.0] }));
                    n_layers += 1;
                }
            }
            g.suns[i] = su;
        }
        let mut sky_job = None;
        if p.sky {
            let up = [0.0, 1.0, 0.0];
            if let Some(fr) = shadow_frame(up, scene) {
                g.sky = SunU {
                    l: v4(up, SKY_TAN_HALF),
                    e: [0.0, 0.0, 0.0, -1.0],
                    u: v4(fr.u, fr.u0),
                    v: v4(fr.v, fr.v0),
                    d: [fr.extent / SKY_MAP as f32, fr.max_d, fr.min_d, SKY_MAP as f32],
                };
                sky_job = Some(ShadowU { u: g.sky.u, v: g.sky.v, l: v4(up, fr.min_d), r: [fr.extent, fr.max_d, 0.0, 0.0] });
                g.counts[2] = 1;
            }
        }
        g.counts[0] = p.suns.len().min(MAX_SUNS) as u32;
        let shadow_tex = self.shadow_layers(n_layers);
        let this = &*self;

        g.cam = [p.f, p.aspect, w as f32, h as f32];
        g.cam2 = [ss as f32, p.exposure, match p.view {
            crate::model::View::AgX => 0.0,
            crate::model::View::Filmic => 1.0,
            crate::model::View::Standard => 2.0,
        }, p.unit];
        g.center = v4(p.center, p.env_strength);
        g.envp = [p.env_rot.0, p.env_rot.1, p.ao_radius, p.ao_strength];
        if let Some((y, op, size)) = p.floor {
            g.floor = [1.0, y, op, size];
        }
        if let Some((c, s)) = p.rim {
            g.rim = v4(c, s);
        }
        for (i, c) in p.env.sh().iter().enumerate() {
            g.sh[i] = v4(*c, 0.0);
        }
        for (i, k) in crate::model::ssao_kernel().iter().enumerate() {
            g.kernel[i] = v4(*k, 0.0);
        }
        for (i, o) in DISK.iter().enumerate() {
            g.disk[i] = [o[0], o[1], 0.0, 0.0];
        }
        for (i, pt) in p.points.iter().take(MAX_POINTS).enumerate() {
            g.points[i * 2] = v4(pt.p, 0.0);
            g.points[i * 2 + 1] = v4(pt.e, 0.0);
        }
        g.counts[1] = p.points.len().min(MAX_POINTS) as u32;

        let gbuf = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::bytes_of(&g), usage: wgpu::BufferUsages::UNIFORM });
        let cam = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&[p.f, p.aspect, p.dist * 0.02, 0.0]),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let down = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::bytes_of(&[ss, 0, 0, 0]), usage: wgpu::BufferUsages::UNIFORM });

        let mut enc = d.create_command_encoder(&Default::default());
        let n_idx = idx.len() as u32;
        let shadow_pass = |enc: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, su: &ShadowU| {
            let ub = d.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: None, contents: bytemuck::bytes_of(su), usage: wgpu::BufferUsages::UNIFORM });
            let bg = d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &this.shadow_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 20, resource: ub.as_entire_binding() }],
            });
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            rp.set_pipeline(&this.shadow_pipe);
            rp.set_bind_group(0, &bg, &[]);
            rp.set_vertex_buffer(0, vbuf.slice(..));
            rp.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
            rp.draw_indexed(0..n_idx, 0, 0..1);
        };
        for (layer, su) in &shadow_jobs {
            let view = shadow_tex.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_array_layer: *layer,
                array_layer_count: Some(1),
                ..Default::default()
            });
            shadow_pass(&mut enc, &view, su);
        }
        let sky_view = this.sky.create_view(&Default::default());
        if let Some(su) = &sky_job {
            shadow_pass(&mut enc, &sky_view, su);
        }
        if shadow_jobs.is_empty() {
            // Clear the unused layer so the shader reads "no shadow".
            let view = shadow_tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2), base_array_layer: 0, array_layer_count: Some(1), ..Default::default() });
            enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: None,
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &view,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
        }

        let shadow_array_view = shadow_tex.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let t = this.targets.as_ref().unwrap();
        // G-buffer.
        {
            let bg = d.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &this.gbuf_bgl, entries: &[wgpu::BindGroupEntry { binding: 21, resource: cam.as_entire_binding() }] });
            fn clear(v: &wgpu::TextureView) -> Option<wgpu::RenderPassColorAttachment<'_>> {
                Some(wgpu::RenderPassColorAttachment {
                    view: v,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })
            }
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gbuffer"),
                color_attachments: &[clear(&t.nrm), clear(&t.vz)],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &t.depth,
                    depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Store }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            rp.set_scissor_rect(cx0 * ss, cy0 * ss, cw * ss, ch * ss);
            rp.set_pipeline(&this.gbuf_pipe);
            rp.set_bind_group(0, &bg, &[]);
            rp.set_vertex_buffer(0, vbuf.slice(..));
            rp.set_index_buffer(ibuf.slice(..), wgpu::IndexFormat::Uint32);
            rp.draw_indexed(0..n_idx, 0, 0..1);
        }
        // Lighting.
        {
            let mut entries = vec![
                wgpu::BindGroupEntry { binding: 0, resource: gbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: mbuf.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&t.nrm) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&t.vz) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&shadow_array_view) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&sky_view) },
            ];
            for (i, v) in env_views.iter().enumerate() {
                entries.push(wgpu::BindGroupEntry { binding: 6 + i as u32, resource: wgpu::BindingResource::TextureView(v) });
            }
            entries.push(wgpu::BindGroupEntry { binding: 13, resource: wgpu::BindingResource::Sampler(&this.env_samp) });
            let bg = d.create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout: &this.light_bgl, entries: &entries });
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("light"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.lit,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.set_scissor_rect(cx0 * ss, cy0 * ss, cw * ss, ch * ss);
            rp.set_pipeline(&this.light_pipe);
            rp.set_bind_group(0, &bg, &[]);
            rp.draw(0..3, 0..1);
        }
        // Downsample.
        {
            let bg = d.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &this.down_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 22, resource: down.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 23, resource: wgpu::BindingResource::TextureView(&t.lit) },
                ],
            });
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("down"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.out_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                })],
                ..Default::default()
            });
            rp.set_scissor_rect(cx0, cy0, cw, ch);
            rp.set_pipeline(&this.down_pipe);
            rp.set_bind_group(0, &bg, &[]);
            rp.draw(0..3, 0..1);
        }
        let crop_row = (cw * 4).div_ceil(256) * 256;
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo { texture: &t.out, mip_level: 0, origin: wgpu::Origin3d { x: cx0, y: cy0, z: 0 }, aspect: wgpu::TextureAspect::All },
            wgpu::TexelCopyBufferInfo { buffer: &t.readback, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(crop_row), rows_per_image: Some(ch) } },
            wgpu::Extent3d { width: cw, height: ch, depth_or_array_layers: 1 },
        );
        this.queue.submit([enc.finish()]);
        crate::render::prof("3d:encode+submit", t0);
        let t1 = std::time::Instant::now();

        let (tx, rx) = std::sync::mpsc::channel();
        t.readback.map_async(wgpu::MapMode::Read, .., move |r| {
            let _ = tx.send(r);
        });
        d.poll(wgpu::PollType::wait_indefinitely()).map_err(|e| anyhow!("poll: {e}"))?;
        rx.recv().map_err(|_| anyhow!("map callback dropped"))?.map_err(|e| anyhow!("map: {e}"))?;
        crate::render::prof("3d:gpu-run+wait", t1);
        let mut px = vec![0u8; (dev_w * dev_h * 4) as usize];
        {
            let data = t.readback.get_mapped_range(..).map_err(|e| anyhow!("{e:?}"))?;
            let (row, crow) = ((dev_w * 4) as usize, (cw * 4) as usize);
            for y in 0..ch as usize {
                let src = y * crop_row as usize;
                let dst = (cy0 as usize + y) * row + cx0 as usize * 4;
                px[dst..dst + crow].copy_from_slice(&data[src..src + crow]);
            }
        }
        t.readback.unmap();
        Pixmap::from_vec(px, IntSize::from_wh(dev_w, dev_h).ok_or_else(|| anyhow!("model size"))?).ok_or_else(|| anyhow!("model pixmap"))
    }
}
