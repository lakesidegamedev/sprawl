//! The wgpu renderer. Offscreen by default; a `SurfaceTarget` lets a host window present the
//! same picture. No UI or windowing code lives here.

use crate::camera::{Camera, View};
use crate::local_light::{self, LightGrid};
use crate::mesh::{Mesh, VERTEX_BYTES};
use crate::scene::Scene;
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3, Vec4};
use std::time::{Duration, Instant};
use wgpu::util::DeviceExt;

const SHADER: &str = include_str!("shader.wgsl");
const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const COLOUR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
// The outline pass needs only two channels: distance (as f32 bits) and face ID.
const COMPACT_AUX_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rg32Uint;
const WIDE_AUX_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba32Uint;
const FOG_STRIDE: u32 = 2;
const FOG_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
// The bits of 1.0e9_f32, the far distance that an empty pixel holds.
const AUX_FAR_BITS: f64 = 1_315_859_240.0;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

#[derive(Clone, Debug)]
pub struct Style {
    /// Unit vector from the ground toward the sun (x east, y north, z up).
    pub sun: [f32; 3],
    /// Render at this many times the output size and average down. 2 gives crisp edges.
    pub supersample: u32,
    /// Shadow map side in texels.
    pub shadow_size: u32,
    /// Ink line width in render pixels, 1 or 2.
    pub ink_width: u32,
    /// Ink colour.
    pub ink: [u8; 3],
    /// How far an ink line takes the colour of the face it borders instead of the ink colour:
    /// 0 is the flat ink line, 1 a darker line of the face's own colour.
    pub ink_soft: f32,
    /// Brightness multiplier of a shadowed face.
    pub shadow_tone: f32,
    /// Draw chunks that are small on screen in their simpler far form (no ink, no small parts).
    pub lod: bool,
    /// Scale of world render targets on window surfaces. The UI stays native.
    pub window_world_scale: f32,
    /// Finer volume sampling, temporal antialiasing and detailed surface lighting.
    pub high_detail: bool,
    /// Soft focus at the top and bottom of the gameplay camera.
    pub tilt_shift: bool,
    /// Darken creases and the ground at the foot of walls from the depth of the picture.
    pub contact_shade: bool,
    /// Wait for the display refresh when presenting to a window (off may tear but lowers latency).
    pub vsync: bool,
    /// Volumetric cloud tier: 0 = Off, 1 = Standard, 2 = Volumetric, 3 = Ultra.
    pub cloud_quality: u8,
    /// Multi-mip dual-Kawase HDR bloom for sunlit glints, lamps, windows, and lightning.
    pub bloom: bool,
    /// Physical Rayleigh/Mie sky scattering, cirrus wisps, sun shafts, and bounce irradiance.
    pub atmospheric_lighting: bool,
}

/// A chunk uses its far form when one metre of it spans less than this share of the frame height
/// (a 14 m building is then under about 1.5 percent of the frame, 16 pixels at 1080p).
const LOD_FAR_SHARE: f32 = 0.0011;
/// Street lamps beyond this many metres from the eye are not drawn.
const LAMP_FAR: f32 = 1600.0;

impl Default for Style {
    fn default() -> Style {
        // south east and high, the mockup sun
        let s = Vec3::new(0.55, -0.35, 0.76).normalize();
        Style {
            sun: [s.x, s.y, s.z],
            supersample: 2,
            shadow_size: 4096,
            ink_width: 2,
            ink: [28, 30, 38],
            ink_soft: 0.7,
            shadow_tone: 0.60,
            lod: true,
            window_world_scale: 1.0,
            high_detail: false,
            tilt_shift: false,
            contact_shade: true,
            vsync: true,
            cloud_quality: 2,
            bloom: true,
            atmospheric_lighting: true,
        }
    }
}

/// The ground greens as the season tints them; the same sums as `season_ground` in the shader.
fn season_ground(c: [f64; 3], season: f32) -> [f64; 3] {
    match season as u32 {
        1 => [c[0] * 1.25 + 0.04, c[1] * 0.82, c[2] * 0.7],
        2 => [c[0] * 1.06 + 0.02, c[1] * 1.04 + 0.02, c[2] * 1.05 + 0.03],
        3 => [c[0] * 0.9, c[1] * 0.96, c[2] * 0.88],
        _ => c,
    }
}

fn pick(c: &GpuChunk, far: bool) -> &GpuMesh {
    match (&c.far, far) {
        (Some(f), true) => f,
        _ => &c.mesh,
    }
}

/// Where a host window gets its picture.
#[derive(Clone, Copy, Debug)]
pub enum SurfaceTarget {
    /// A `CAMetalLayer` (Apple).
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    MetalLayer(*mut std::ffi::c_void),
    /// A Windows window handle (`HWND`).
    Win32(isize),
    /// An X11 window id and the `Display*` it belongs to.
    #[cfg(unix)]
    Xlib {
        window: u64,
        display: *mut std::ffi::c_void,
    },
}

impl SurfaceTarget {
    fn into_wgpu(self) -> Result<wgpu::SurfaceTargetUnsafe, NoAdapter> {
        use raw_window_handle::{
            RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
        };
        #[cfg(unix)]
        use raw_window_handle::{XlibDisplayHandle, XlibWindowHandle};
        let bad = |what: &str| NoAdapter(format!("no {what} to draw into"));
        Ok(match self {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            SurfaceTarget::MetalLayer(layer) => {
                wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(layer)
            }
            SurfaceTarget::Win32(hwnd) => {
                let hwnd = std::num::NonZeroIsize::new(hwnd).ok_or_else(|| bad("window"))?;
                wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(
                        RawDisplayHandle::Windows(WindowsDisplayHandle::new()),
                    ),
                    raw_window_handle: RawWindowHandle::Win32(Win32WindowHandle::new(hwnd)),
                }
            }
            #[cfg(unix)]
            SurfaceTarget::Xlib { window, display } => {
                let display = std::ptr::NonNull::new(display).ok_or_else(|| bad("display"))?;
                if window == 0 {
                    return Err(bad("window"));
                }
                wgpu::SurfaceTargetUnsafe::RawHandle {
                    raw_display_handle: Some(RawDisplayHandle::Xlib(XlibDisplayHandle::new(
                        Some(display),
                        0,
                    ))),
                    raw_window_handle: RawWindowHandle::Xlib(XlibWindowHandle::new(
                        window as std::ffi::c_ulong,
                    )),
                }
            }
        })
    }
}

#[derive(Debug)]
pub struct NoAdapter(pub String);

impl std::fmt::Display for NoAdapter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no usable graphics adapter: {}", self.0)
    }
}

impl std::error::Error for NoAdapter {}

#[derive(Clone, Debug)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: String,
    pub device_type: String,
}

#[derive(Clone, Debug, Default)]
pub struct FrameStats {
    pub width: u32,
    pub height: u32,
    pub draw_calls: usize,
    pub chunks_drawn: usize,
    pub chunks_total: usize,
    /// Chunks drawn in their far form.
    pub chunks_far: usize,
    pub triangles: usize,
    /// Scene upload (first frame of a scene only).
    pub upload: Duration,
    /// Submit to finished readback.
    pub gpu_wait: Duration,
    pub total: Duration,
}

pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8, alpha 255.
    pub rgba: Vec<u8>,
    pub stats: FrameStats,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Globals {
    view_proj: [[f32; 4]; 4],
    light_vp: [[f32; 4]; 4],
    inv_view_proj: [[f32; 4]; 4],
    previous_view_proj: [[f32; 4]; 4],
    /// Eye position in metres, and the camera near plane.
    eye: [f32; 4],
    /// Fog colour and density.
    fog: [f32; 4],
    /// Terrain texture base height, height range, inverse map size, and inverse texture size.
    terrain: [f32; 4],
    /// Lower tile coordinate and strength of local night lighting.
    local_lights: [f32; 4],
    /// Conversion from native surface pixels to world texture pixels.
    resolve: [f32; 4],
    sun: [f32; 4],
    ink: [f32; 4],
    shade: [f32; 4],
    screen: [f32; 4],
    tone: [f32; 4],
    look: [f32; 4],
    /// snow cover, wet ground, wind east and north
    wx: [f32; 4],
    /// Rain, snowfall, and the origin of the active weather cells.
    precipitation: [f32; 4],
    weather_flow: [f32; 4],
    lightning: [f32; 4],
    temporal: [f32; 4],
    /// x: 1 when the scene has a calendar (so season 0 is a real winter, not "no season").
    seasons: [f32; 4],
    /// x: cloud quality (0..=3), y: bloom strength, z: HDR/EDR display output flag, w: atmospheric lighting on.
    hdr_clouds: [f32; 4],
    /// rock look rows, see `rock::RockLook::rows`
    rock: [[f32; 4]; 8],
}

struct GpuMesh {
    vb: wgpu::Buffer,
    cast: Option<wgpu::Buffer>,
    plain: Option<wgpu::Buffer>,
    n_cast: u32,
    n_plain: u32,
}

struct InstanceTemplate {
    mesh: GpuMesh,
    radius: f32,
}

struct GpuChunk {
    rev: u64,
    mesh: GpuMesh,
    far: Option<GpuMesh>,
    lo: Vec3,
    hi: Vec3,
}

struct GpuScene {
    uid: u64,
    ground_rev: u64,
    ground: GpuMesh,
    chunks: Vec<GpuChunk>,
    fog_terrain: wgpu::TextureView,
    fog_land: crate::Land,
}

struct Targets {
    w: u32,
    h: u32,
    colour: wgpu::TextureView,
    aux: wgpu::TextureView,
    depth: wgpu::TextureView,
    readback: Option<Readback>,
    edge_group: wgpu::BindGroup,
    high_detail: bool,
    fog_view: wgpu::TextureView,
    fog_composite: [wgpu::BindGroup; 2],
    resolved: [wgpu::TextureView; 2],
    bloom_mips: [wgpu::TextureView; 4],
    bloom_prefilter_bg: [wgpu::BindGroup; 2],
    bloom_down_bg: [wgpu::BindGroup; 3],
    bloom_up_bg: [wgpu::BindGroup; 3],
    present: [wgpu::BindGroup; 2],
    present_no_bloom: [wgpu::BindGroup; 2],
}

struct Readback {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    buffer: wgpu::Buffer,
    padded: u32,
}

struct ShadowMap {
    size: u32,
    view: wgpu::TextureView,
}

struct SurfaceState {
    surface: wgpu::Surface<'static>,
    format: wgpu::TextureFormat,
    alpha: wgpu::CompositeAlphaMode,
    size: Option<(u32, u32)>,
    vsync: bool,
}

pub struct Renderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    info: AdapterSummary,
    /// Samples per pixel in the scene pass (4, or 1 when the adapter cannot).
    msaa: u32,
    aux_format: wgpu::TextureFormat,
    layout0: wgpu::BindGroupLayout,
    layout1: wgpu::BindGroupLayout,
    module: wgpu::ShaderModule,
    present_layout: wgpu::PipelineLayout,
    present_bind_layout: wgpu::BindGroupLayout,
    bloom_bind_layout: wgpu::BindGroupLayout,
    bloom_sampler: wgpu::Sampler,
    bloom_zero_view: wgpu::TextureView,
    bloom_prefilter_pipeline: wgpu::RenderPipeline,
    bloom_down_pipeline: wgpu::RenderPipeline,
    bloom_up_pipeline: wgpu::RenderPipeline,
    resolve_pipeline: wgpu::RenderPipeline,
    temporal_frame: u32,
    adapted_exposure: f32,
    probe_texture: wgpu::Texture,
    probe_view: wgpu::TextureView,
    probe_key: Option<(u64, u64, f32)>,
    history: Option<(u64, u64, Mat4, f32)>,
    fog_composite_layout: wgpu::BindGroupLayout,
    fog_sampler: wgpu::Sampler,
    cloud_view: wgpu::TextureView,
    cloud_sampler: wgpu::Sampler,
    local_lights: LightGrid,
    light_texture: wgpu::Texture,
    light_view: wgpu::TextureView,
    fog_pipeline: wgpu::RenderPipeline,
    precipitation_pipeline: wgpu::RenderPipeline,
    main_pipeline: wgpu::RenderPipeline,
    shadow_pipeline: wgpu::RenderPipeline,
    edge_pipelines: Vec<(wgpu::TextureFormat, wgpu::RenderPipeline)>,
    compare: wgpu::Sampler,
    compare_near: wgpu::Sampler,
    uniforms: wgpu::Buffer,
    shadow: Option<ShadowMap>,
    dummy_shadow: wgpu::TextureView,
    targets: Option<Targets>,
    scene: Option<GpuScene>,
    surface: Option<SurfaceState>,
    inst_pipeline: wgpu::RenderPipeline,
    shadow_inst_pipeline: wgpu::RenderPipeline,
    /// Car, smoke puff and person models, drawn instanced.
    templates: Vec<InstanceTemplate>,
    /// Per template: instance buffer and how many instances it holds.
    inst_bufs: Vec<Option<(wgpu::Buffer, usize)>>,
    /// Map view mesh: scene uid, overlay rev, mesh.
    overlay_gpu: Option<(u64, u64, GpuMesh)>,
}

/// 4 samples when the adapter can draw the colour, distance and depth targets at 4x and read the
/// multisampled textures back in a shader; otherwise 1 (the pass then draws as before).
fn pick_samples(adapter: &wgpu::Adapter) -> u32 {
    if std::env::var_os("US_NO_MSAA").is_some() {
        return 1;
    }
    // the iOS simulator's Metal driver ends the app when the 4x targets are created, and no Mac has
    // been checked yet: Metal keeps the single sample path until it is tested on a device
    if adapter.get_info().backend == wgpu::Backend::Metal {
        return 1;
    }
    if !adapter
        .features()
        .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
    {
        return 1;
    }
    let ok = |f: wgpu::TextureFormat| {
        let ff = adapter.get_texture_format_features(f);
        ff.flags.sample_count_supported(4)
            && ff.allowed_usages.contains(
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            )
    };
    let shading = adapter
        .get_downlevel_capabilities()
        .flags
        .contains(wgpu::DownlevelFlags::MULTISAMPLED_SHADING);
    if shading
        && ok(SCENE_FORMAT)
        && (ok(COMPACT_AUX_FORMAT) || ok(WIDE_AUX_FORMAT))
        && ok(DEPTH_FORMAT)
    {
        4
    } else {
        1
    }
}

fn aux_format(adapter: &wgpu::Adapter, samples: u32) -> wgpu::TextureFormat {
    let features = adapter.get_texture_format_features(COMPACT_AUX_FORMAT);
    let usages = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
    if features.allowed_usages.contains(usages) && features.flags.sample_count_supported(samples) {
        COMPACT_AUX_FORMAT
    } else {
        WIDE_AUX_FORMAT
    }
}

/// The shader text with the edge pass set to read `samples` samples per pixel.
fn shader_source(samples: u32) -> String {
    let (tex_f, tex_u) = if samples > 1 {
        (
            "texture_multisampled_2d<f32>",
            "texture_multisampled_2d<u32>",
        )
    } else {
        ("texture_2d<f32>", "texture_2d<u32>")
    };
    SHADER
        .replace("COLOUR_TEX_TYPE", tex_f)
        .replace("AUX_TEX_TYPE", tex_u)
        .replace("SAMPLE_COUNT", &samples.to_string())
}

fn vertex_layout() -> (wgpu::VertexBufferLayout<'static>, ()) {
    const ATTRS: [wgpu::VertexAttribute; 4] =
        wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Unorm8x4, 3 => Uint32];
    (
        wgpu::VertexBufferLayout {
            array_stride: VERTEX_BYTES as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &ATTRS,
        },
        (),
    )
}

fn instance_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: [wgpu::VertexAttribute; 4] =
        wgpu::vertex_attr_array![4 => Float32x4, 5 => Float32, 6 => Uint32, 7 => Uint32];
    wgpu::VertexBufferLayout {
        array_stride: crate::instances::INSTANCE_BYTES as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &ATTRS,
    }
}

impl Renderer {
    /// A renderer that draws offscreen on whatever adapter wgpu finds. With no GPU that is the
    /// Mesa software Vulkan driver.
    pub fn new() -> Result<Renderer, NoAdapter> {
        Renderer::create(None)
    }

    /// A renderer that presents into a host window.
    ///
    /// # Safety
    /// The target must stay valid for as long as the renderer lives.
    pub unsafe fn for_window(target: SurfaceTarget) -> Result<Renderer, NoAdapter> {
        Renderer::create(Some(target))
    }

    /// A renderer that presents into a window from a safe handle (for example an
    /// `Arc<winit::window::Window>`). Works on every platform winit does, including Wayland.
    ///
    /// The window's display is handed to wgpu as well, so the OpenGL backend can present when
    /// Vulkan is missing (bare Linux machines, software-only test runners).
    pub fn for_window_handle<W>(window: W) -> Result<Renderer, NoAdapter>
    where
        W: Into<wgpu::SurfaceTarget<'static>>
            + wgpu::rwh::HasDisplayHandle
            + std::fmt::Debug
            + Send
            + Sync
            + Clone
            + 'static,
    {
        let instance = wgpu::Instance::new(
            wgpu::InstanceDescriptor::new_with_display_handle_from_env(Box::new(window.clone())),
        );
        let surface = instance
            .create_surface(window)
            .map_err(|e| NoAdapter(e.to_string()))?;
        Renderer::create_with(instance, Some(surface))
    }

    fn create(target: Option<SurfaceTarget>) -> Result<Renderer, NoAdapter> {
        let instance = wgpu::Instance::default();
        let surface: Option<wgpu::Surface<'static>> = match target {
            None => None,
            Some(target) => Some(
                unsafe { instance.create_surface_unsafe(target.into_wgpu()?) }
                    .map_err(|e| NoAdapter(e.to_string()))?,
            ),
        };
        Renderer::create_with(instance, surface)
    }

    fn create_with(
        instance: wgpu::Instance,
        surface: Option<wgpu::Surface<'static>>,
    ) -> Result<Renderer, NoAdapter> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: surface.as_ref(),
            apply_limit_buckets: false,
        }))
        .map_err(|e| NoAdapter(e.to_string()))?;
        let surface = match surface {
            None => None,
            Some(surface) => {
                let caps = surface.get_capabilities(&adapter);
                // the shader writes display colours as they are, so the surface must be linear
                let format = [
                    wgpu::TextureFormat::Bgra8Unorm,
                    wgpu::TextureFormat::Rgba8Unorm,
                ]
                .into_iter()
                .find(|f| caps.formats.contains(f))
                .ok_or_else(|| NoAdapter("the display has no linear colour format".into()))?;
                let alpha = caps
                    .alpha_modes
                    .first()
                    .copied()
                    .unwrap_or(wgpu::CompositeAlphaMode::Auto);
                Some(SurfaceState {
                    surface,
                    format,
                    alpha,
                    size: None,
                    vsync: true,
                })
            }
        };
        let ai = adapter.get_info();
        let info = AdapterSummary {
            name: ai.name.clone(),
            backend: format!("{:?}", ai.backend),
            device_type: format!("{:?}", ai.device_type),
        };
        let mut msaa = pick_samples(&adapter);
        let request = |limits: wgpu::Limits, msaa: u32| {
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("us-render"),
                // 4x sampling of the distance target needs the adapter specific format flags
                required_features: if msaa > 1 {
                    wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
                } else {
                    wgpu::Features::empty()
                },
                required_limits: limits,
                ..Default::default()
            }))
        };
        let try_all = |msaa: u32| {
            request(
                wgpu::Limits::default().using_resolution(adapter.limits()),
                msaa,
            )
            .or_else(|_| request(adapter.limits(), msaa))
        };
        let (device, queue) = match try_all(msaa) {
            Ok(d) => d,
            Err(_) if msaa > 1 => {
                msaa = 1;
                try_all(1).map_err(|e| NoAdapter(e.to_string()))?
            }
            Err(e) => return Err(NoAdapter(e.to_string())),
        };

        let aux_format = aux_format(&adapter, msaa);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("scene"),
            source: wgpu::ShaderSource::Wgsl(shader_source(msaa).into()),
        });
        let entry = |binding, visibility, ty| wgpu::BindGroupLayoutEntry {
            binding,
            visibility,
            ty,
            count: None,
        };
        let vf = wgpu::ShaderStages::VERTEX_FRAGMENT;
        let layout0 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &[
                entry(
                    0,
                    vf,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                entry(
                    1,
                    vf,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    2,
                    vf,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                ),
                entry(
                    3,
                    vf,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    4,
                    vf,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                entry(
                    5,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    6,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    7,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                ),
                entry(
                    8,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let tex_unfilterable = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: msaa > 1,
        };
        let tex_uint = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Uint,
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: msaa > 1,
        };
        let layout1 = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("edge inputs"),
            entries: &[
                entry(0, wgpu::ShaderStages::FRAGMENT, tex_unfilterable),
                entry(1, wgpu::ShaderStages::FRAGMENT, tex_uint),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("scene"),
            bind_group_layouts: &[Some(&layout0)],
            immediate_size: 0,
        });
        let single_hdr = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        };
        let fog_composite_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("fog and history"),
                entries: &[
                    entry(0, wgpu::ShaderStages::FRAGMENT, single_hdr),
                    entry(1, wgpu::ShaderStages::FRAGMENT, single_hdr),
                ],
            });
        let bloom_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bloom source"),
            entries: &[
                entry(
                    0,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                entry(
                    2,
                    wgpu::ShaderStages::FRAGMENT,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
            ],
        });
        let bloom_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bloom"),
            bind_group_layouts: &[Some(&layout0), Some(&bloom_bind_layout)],
            immediate_size: 0,
        });
        let bloom_prefilter_pipeline = fullscreen_pipeline(
            &device,
            &module,
            &bloom_layout,
            "fs_bloom_prefilter",
            SCENE_FORMAT,
        );
        let bloom_down_pipeline = fullscreen_pipeline(
            &device,
            &module,
            &bloom_layout,
            "fs_bloom_down",
            SCENE_FORMAT,
        );
        let bloom_up_pipeline = fullscreen_pipeline_blended(
            &device,
            &module,
            &bloom_layout,
            "fs_bloom_up",
            SCENE_FORMAT,
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::One,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent::REPLACE,
            },
        );
        let bloom_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bloom clamp"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let bloom_zero_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("zero bloom"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SCENE_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let present_bind_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("resolved world"),
                entries: &[
                    entry(
                        0,
                        wgpu::ShaderStages::FRAGMENT,
                        wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                    ),
                    entry(
                        1,
                        wgpu::ShaderStages::FRAGMENT,
                        wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                    ),
                    entry(
                        2,
                        wgpu::ShaderStages::FRAGMENT,
                        wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    ),
                ],
            });
        let present_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("present world"),
            bind_group_layouts: &[Some(&layout0), Some(&present_bind_layout)],
            immediate_size: 0,
        });
        let fog_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("fog terrain"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let fog_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fog volume"),
            bind_group_layouts: &[Some(&layout0), Some(&layout1)],
            immediate_size: 0,
        });
        let fog_pipeline = fullscreen_pipeline(&device, &module, &fog_layout, "fs_fog", FOG_FORMAT);
        let edge_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("edge"),
            bind_group_layouts: &[Some(&layout0), Some(&layout1), Some(&fog_composite_layout)],
            immediate_size: 0,
        });
        let resolve_pipeline =
            fullscreen_pipeline(&device, &module, &edge_layout, "fs_edge", SCENE_FORMAT);
        let (vbl, _) = vertex_layout();
        let depth_state = |bias: wgpu::DepthBiasState| wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias,
        };
        let shadow_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(vbl.clone())],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(depth_state(wgpu::DepthBiasState {
                constant: 2,
                slope_scale: 2.0,
                clamp: 0.0,
            })),
            multisample: wgpu::MultisampleState::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        let precipitation_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("world precipitation"),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_precipitation"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: Some(wgpu::DepthStencilState {
                    depth_write_enabled: Some(false),
                    ..depth_state(wgpu::DepthBiasState::default())
                }),
                multisample: wgpu::MultisampleState {
                    count: msaa,
                    mask: !0,
                    alpha_to_coverage_enabled: false,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_precipitation"),
                    compilation_options: Default::default(),
                    targets: &[
                        Some(wgpu::ColorTargetState {
                            format: SCENE_FORMAT,
                            blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                        Some(wgpu::ColorTargetState {
                            format: aux_format,
                            blend: None,
                            write_mask: wgpu::ColorWrites::empty(),
                        }),
                    ],
                }),
                multiview_mask: None,
                cache: None,
            });
        let main_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("main"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(vbl)],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(depth_state(wgpu::DepthBiasState::default())),
            multisample: wgpu::MultisampleState {
                count: msaa,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: SCENE_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: aux_format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
            }),
            multiview_mask: None,
            cache: None,
        });
        let (vbl2, _) = vertex_layout();
        let shadow_inst_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow instances"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_inst_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(vbl2.clone()), Some(instance_layout())],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(depth_state(wgpu::DepthBiasState {
                constant: 2,
                slope_scale: 2.0,
                clamp: 0.0,
            })),
            multisample: wgpu::MultisampleState::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        let inst_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("instances"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_inst"),
                compilation_options: Default::default(),
                buffers: &[Some(vbl2), Some(instance_layout())],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(depth_state(wgpu::DepthBiasState::default())),
            multisample: wgpu::MultisampleState {
                count: msaa,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: SCENE_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: aux_format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
            }),
            multiview_mask: None,
            cache: None,
        });
        let comparison_sampler = |filter| {
            device.create_sampler(&wgpu::SamplerDescriptor {
                mag_filter: filter,
                min_filter: filter,
                compare: Some(wgpu::CompareFunction::LessEqual),
                ..Default::default()
            })
        };
        let compare = comparison_sampler(wgpu::FilterMode::Nearest);
        let compare_near = comparison_sampler(wgpu::FilterMode::Linear);
        let light_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("local lights"),
            size: light_extent(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Float,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let light_view = light_texture.create_view(&Default::default());
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_shadow = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("dummy shadow"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let probe_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("local reflection probes"),
            size: probe_extent(),
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let probe_view = probe_texture.create_view(&Default::default());
        let edge = crate::cloud_noise::SIZE;
        let noise_size = wgpu::Extent3d {
            width: edge,
            height: edge,
            depth_or_array_layers: edge,
        };
        let cloud_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("3D cloud density noise"),
            size: noise_size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            cloud_texture.as_image_copy(),
            &crate::cloud_noise::bake(),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(edge * 4),
                rows_per_image: Some(edge),
            },
            noise_size,
        );
        let cloud_view = cloud_texture.create_view(&Default::default());
        let cloud_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("tileable cloud noise"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let mut r = Renderer {
            device,
            queue,
            info,
            msaa,
            aux_format,
            layout0,
            layout1,
            module,
            present_layout,
            present_bind_layout,
            bloom_bind_layout,
            bloom_sampler,
            bloom_zero_view,
            bloom_prefilter_pipeline,
            bloom_down_pipeline,
            bloom_up_pipeline,
            resolve_pipeline,
            temporal_frame: 0,
            adapted_exposure: 1.0,
            probe_texture,
            probe_view,
            probe_key: None,
            history: None,
            fog_composite_layout,
            fog_sampler,
            cloud_view,
            cloud_sampler,
            local_lights: LightGrid::default(),
            light_texture,
            light_view,
            fog_pipeline,
            precipitation_pipeline,
            main_pipeline,
            shadow_pipeline,
            edge_pipelines: Vec::new(),
            compare,
            compare_near,
            uniforms,
            shadow: None,
            dummy_shadow,
            targets: None,
            scene: None,
            surface,
            inst_pipeline,
            shadow_inst_pipeline,
            templates: Vec::new(),
            inst_bufs: (0..25).map(|_| None).collect(),
            overlay_gpu: None,
        };
        for (mesh, label) in [
            (crate::instances::car_mesh(), "car"),
            (crate::instances::puff_mesh(), "puff"),
            (crate::instances::person_mesh(), "person"),
            (crate::instances::lamp_mesh(), "lamp"),
            (crate::trains::Vehicle::Loco.mesh(), "locomotive"),
            (crate::trains::Vehicle::Coach.mesh(), "coach"),
            (crate::trains::Vehicle::Hopper.mesh(), "hopper"),
            (crate::trains::Vehicle::Boxcar.mesh(), "box car"),
            (crate::trains::Vehicle::Tram2.mesh(), "tram"),
            (crate::trains::Vehicle::Tram3.mesh(), "long tram"),
            (crate::emergency::RigKind::FireEngine.mesh(), "fire engine"),
            (crate::emergency::RigKind::PoliceCar.mesh(), "police car"),
            (crate::emergency::RigKind::Ambulance.mesh(), "ambulance"),
            (crate::emergency::flame_mesh(), "flame"),
            (crate::weather::water_tile_mesh(), "flood water"),
        ] {
            r.add_template(&mesh, label);
        }
        for v in crate::fleet::Vehicle::ALL {
            r.add_template(&v.mesh(), v.name());
        }
        for p in crate::fleet::Prop::ALL {
            r.add_template(&p.mesh(), p.name());
        }
        Ok(r)
    }

    pub fn adapter(&self) -> &AdapterSummary {
        &self.info
    }

    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Format of the window surface, if this renderer has one.
    pub fn surface_format(&self) -> Option<wgpu::TextureFormat> {
        self.surface.as_ref().map(|s| s.format)
    }

    fn edge_pipeline_index(&mut self, format: wgpu::TextureFormat) -> usize {
        if let Some(i) = self.edge_pipelines.iter().position(|(f, _)| *f == format) {
            return i;
        }
        let p = fullscreen_pipeline(
            &self.device,
            &self.module,
            &self.present_layout,
            "fs_present",
            format,
        );
        self.edge_pipelines.push((format, p));
        self.edge_pipelines.len() - 1
    }

    fn add_template(&mut self, mesh: &Mesh, label: &str) {
        let radius = mesh
            .vertices
            .iter()
            .map(|v| Vec3::from(v.pos).length_squared())
            .fold(0.0, f32::max)
            .sqrt();
        self.templates.push(InstanceTemplate {
            mesh: self.upload_mesh(mesh, label),
            radius,
        });
    }

    fn upload_mesh(&self, m: &Mesh, label: &str) -> GpuMesh {
        let buf = |data: &[u8], usage| {
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents: data,
                    usage,
                })
        };
        let zero = [crate::mesh::Vertex::zeroed()];
        let verts: &[crate::mesh::Vertex] = if m.vertices.is_empty() {
            &zero
        } else {
            &m.vertices
        };
        let vb = buf(bytemuck::cast_slice(verts), wgpu::BufferUsages::VERTEX);
        let idx = |v: &Vec<u32>| {
            (!v.is_empty()).then(|| buf(bytemuck::cast_slice(v), wgpu::BufferUsages::INDEX))
        };
        GpuMesh {
            vb,
            cast: idx(&m.cast),
            plain: idx(&m.plain),
            n_cast: m.cast.len() as u32,
            n_plain: m.plain.len() as u32,
        }
    }

    fn upload_fog_terrain(&self, land: &crate::Land) -> wgpu::TextureView {
        let n = land.n();
        let base = land.min_height();
        let range = (land.max_height() - base).max(1.0);
        let size = wgpu::Extent3d {
            width: n as u32,
            height: n as u32,
            depth_or_array_layers: 1,
        };
        // Store elevation and the relative depth of nearby hollows in one filtered lookup.
        let mut bytes = Vec::with_capacity(n * n * 4);
        for y in 0..n {
            for x in 0..n {
                let x = x as f32 * land.step();
                let y = y as f32 * land.step();
                let h = land.height(x, y);
                let around = (land.height(x + 24.0, y)
                    + land.height(x - 24.0, y)
                    + land.height(x, y + 24.0)
                    + land.height(x, y - 24.0))
                    * 0.25;
                let hollow = ((around - h + 6.0) / 11.0).clamp(0.0, 1.0);
                let value = ((h - base) / range * 65535.0).round() as u16;
                bytes.extend(value.to_be_bytes());
                bytes.extend([(hollow * 255.0).round() as u8, 255]);
            }
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fog terrain elevation"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            &bytes,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(size.width * 4),
                rows_per_image: None,
            },
            size,
        );
        texture.create_view(&Default::default())
    }

    fn ensure_scene(&mut self, scene: &Scene) {
        let same = self.scene.as_ref().is_some_and(|s| s.uid == scene.uid);
        if !same {
            self.scene = None;
            let ground = self.upload_mesh(&scene.ground, "ground");
            let chunks = scene
                .chunks
                .iter()
                .map(|c| GpuChunk {
                    rev: c.rev,
                    mesh: self.upload_mesh(&c.mesh, "chunk"),
                    far: c.far.as_ref().map(|f| self.upload_mesh(f, "chunk far")),
                    lo: c.lo,
                    hi: c.hi,
                })
                .collect();
            let fog_terrain = self.upload_fog_terrain(&scene.land);
            self.scene = Some(GpuScene {
                uid: scene.uid,
                ground_rev: scene.ground_rev,
                ground,
                chunks,
                fog_terrain,
                fog_land: scene.land.clone(),
            });
            return;
        }
        // same scene: upload only what changed
        let mut gpu = self.scene.take().unwrap();
        if gpu.ground_rev != scene.ground_rev {
            gpu.ground = self.upload_mesh(&scene.ground, "ground");
            gpu.ground_rev = scene.ground_rev;
        }
        if !gpu.fog_land.shares_grid_with(&scene.land) {
            gpu.fog_terrain = self.upload_fog_terrain(&scene.land);
            gpu.fog_land = scene.land.clone();
        }
        gpu.chunks.truncate(scene.chunks.len());
        for (i, c) in scene.chunks.iter().enumerate() {
            if i < gpu.chunks.len() && gpu.chunks[i].rev == c.rev {
                continue;
            }
            let g = GpuChunk {
                rev: c.rev,
                mesh: self.upload_mesh(&c.mesh, "chunk"),
                far: c.far.as_ref().map(|f| self.upload_mesh(f, "chunk far")),
                lo: c.lo,
                hi: c.hi,
            };
            if i < gpu.chunks.len() {
                gpu.chunks[i] = g;
            } else {
                gpu.chunks.push(g);
            }
        }
        self.scene = Some(gpu);
    }

    fn ensure_shadow(&mut self, size: u32) {
        if self.shadow.as_ref().is_some_and(|s| s.size == size) {
            return;
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("shadow"),
            size: wgpu::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        self.shadow = Some(ShadowMap {
            size,
            view: tex.create_view(&Default::default()),
        });
    }

    fn ensure_targets(&mut self, w: u32, h: u32, capture: bool, high_detail: bool) {
        let fog_stride = FOG_STRIDE;
        if self.targets.as_ref().is_some_and(|t| {
            t.w == w && t.h == h && t.high_detail == high_detail && t.readback.is_some() == capture
        }) {
            return;
        }
        self.targets = None;
        self.history = None;
        let msaa = self.msaa;
        let make_n = |label: &str, format, usage, samples: u32| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let make = |label: &str, format, usage| make_n(label, format, usage, 1);
        let rt = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let colour = make_n("colour", SCENE_FORMAT, rt, msaa).create_view(&Default::default());
        let aux = make_n("aux", self.aux_format, rt, msaa).create_view(&Default::default());
        let depth = make_n(
            "depth",
            DEPTH_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT,
            msaa,
        )
        .create_view(&Default::default());
        let readback = capture.then(|| {
            let texture = make(
                "out",
                COLOUR_FORMAT,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            );
            let view = texture.create_view(&Default::default());
            let padded = (w * 4).div_ceil(256) * 256;
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("readback"),
                size: padded as u64 * h as u64,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            Readback {
                texture,
                view,
                buffer,
                padded,
            }
        });
        let edge_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("edge inputs"),
            layout: &self.layout1,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&colour),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&aux),
                },
            ],
        });
        let fog_view = self
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("ground fog buffer"),
                size: wgpu::Extent3d {
                    width: w.div_ceil(fog_stride),
                    height: h.div_ceil(fog_stride),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FOG_FORMAT,
                usage: rt,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let resolved = [
            make("HDR world resolve", SCENE_FORMAT, rt).create_view(&Default::default()),
            if high_detail {
                make("temporal history", SCENE_FORMAT, rt).create_view(&Default::default())
            } else {
                self.device
                    .create_texture(&wgpu::TextureDescriptor {
                        label: Some("disabled temporal history"),
                        size: wgpu::Extent3d {
                            width: 1,
                            height: 1,
                            depth_or_array_layers: 1,
                        },
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: SCENE_FORMAT,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING,
                        view_formats: &[],
                    })
                    .create_view(&Default::default())
            },
        ];
        let fog_composite = std::array::from_fn(|i| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("fog and previous resolve"),
                layout: &self.fog_composite_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&fog_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&resolved[1 - i]),
                    },
                ],
            })
        });
        let make_bloom_mip = |level: u32| {
            let bw = (w >> level).max(1);
            let bh = (h >> level).max(1);
            self.device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("bloom mip"),
                    size: wgpu::Extent3d {
                        width: bw,
                        height: bh,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: SCENE_FORMAT,
                    usage: rt,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let bloom_mips = [
            make_bloom_mip(1),
            make_bloom_mip(2),
            make_bloom_mip(3),
            make_bloom_mip(4),
        ];
        let bloom_bg = |view: &wgpu::TextureView| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bloom input"),
                layout: &self.bloom_bind_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.bloom_sampler),
                    },
                ],
            })
        };
        let bloom_prefilter_bg = std::array::from_fn(|i| bloom_bg(&resolved[i]));
        let bloom_down_bg = std::array::from_fn(|i| bloom_bg(&bloom_mips[i]));
        let bloom_up_bg = std::array::from_fn(|i| bloom_bg(&bloom_mips[i + 1]));
        let present = std::array::from_fn(|i| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("current world resolve"),
                layout: &self.present_bind_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&resolved[i]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&bloom_mips[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.bloom_sampler),
                    },
                ],
            })
        });
        let present_no_bloom = std::array::from_fn(|i| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("current world resolve (no bloom)"),
                layout: &self.present_bind_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&resolved[i]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&self.bloom_zero_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.bloom_sampler),
                    },
                ],
            })
        });
        self.targets = Some(Targets {
            w,
            h,
            colour,
            aux,
            depth,
            readback,
            edge_group,
            high_detail,
            fog_view,
            fog_composite,
            resolved,
            bloom_mips,
            bloom_prefilter_bg,
            bloom_down_bg,
            bloom_up_bg,
            present,
            present_no_bloom,
        });
    }

    /// Render and return tightly packed RGBA8 at `width` x `height`.
    pub fn render_to_rgba(
        &mut self,
        scene: &Scene,
        camera: &Camera,
        style: &Style,
        width: u32,
        height: u32,
    ) -> Frame {
        let t_all = Instant::now();
        let ss = style.supersample.max(1);
        let (rw, rh) = (width * ss, height * ss);
        let mut stats = FrameStats {
            width,
            height,
            ..Default::default()
        };
        let t0 = Instant::now();
        self.ensure_scene(scene);
        stats.upload = t0.elapsed();
        self.ensure_targets(rw, rh, true, style.high_detail);
        let out_view = self
            .targets
            .as_ref()
            .unwrap()
            .readback
            .as_ref()
            .unwrap()
            .view
            .clone();
        let mut enc = self.device.create_command_encoder(&Default::default());
        self.draw_frame(
            &mut enc,
            scene,
            camera,
            style,
            rw,
            rh,
            [rw, rh],
            &out_view,
            COLOUR_FORMAT,
            &mut stats,
        );
        let readback = self.targets.as_ref().unwrap().readback.as_ref().unwrap();
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &readback.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback.buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(readback.padded),
                    rows_per_image: Some(rh),
                },
            },
            wgpu::Extent3d {
                width: rw,
                height: rh,
                depth_or_array_layers: 1,
            },
        );
        let t1 = Instant::now();
        self.queue.submit([enc.finish()]);
        let slice = readback.buffer.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| r.expect("map readback"));
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
        stats.gpu_wait = t1.elapsed();
        let data = slice.get_mapped_range().expect("mapped");
        let mut rgba = vec![255u8; (width * height * 4) as usize];
        let area = ss * ss;
        for y in 0..height {
            for x in 0..width {
                let mut acc = [0u32; 3];
                for sy in 0..ss {
                    let row = &data[((y * ss + sy) * readback.padded) as usize..];
                    for sx in 0..ss {
                        let s = ((x * ss + sx) * 4) as usize;
                        acc[0] += row[s] as u32;
                        acc[1] += row[s + 1] as u32;
                        acc[2] += row[s + 2] as u32;
                    }
                }
                let d = ((y * width + x) * 4) as usize;
                rgba[d] = ((acc[0] + area / 2) / area) as u8;
                rgba[d + 1] = ((acc[1] + area / 2) / area) as u8;
                rgba[d + 2] = ((acc[2] + area / 2) / area) as u8;
            }
        }
        drop(data);
        readback.buffer.unmap();
        stats.total = t_all.elapsed();
        Frame {
            width,
            height,
            rgba,
            stats,
        }
    }

    /// Render straight into the window surface given to `for_window`, at the surface's size.
    /// Returns None when the surface has no frame to draw into right now.
    pub fn render_to_surface(
        &mut self,
        scene: &Scene,
        camera: &Camera,
        style: &Style,
        width: u32,
        height: u32,
    ) -> Option<FrameStats> {
        self.render_to_surface_with(scene, camera, style, width, height, |_, _, _, _| {})
    }

    /// Like `render_to_surface`, then calls `overlay(device, queue, encoder, surface_view)` so the
    /// host can draw its UI on top in the same frame before it is presented.
    pub fn render_to_surface_with(
        &mut self,
        scene: &Scene,
        camera: &Camera,
        style: &Style,
        width: u32,
        height: u32,
        overlay: impl FnOnce(&wgpu::Device, &wgpu::Queue, &mut wgpu::CommandEncoder, &wgpu::TextureView),
    ) -> Option<FrameStats> {
        let t_all = Instant::now();
        let (format, frame) = {
            let device = &self.device;
            let st = self.surface.as_mut()?;
            if st.size != Some((width, height)) || st.vsync != style.vsync {
                st.surface.configure(
                    device,
                    &wgpu::SurfaceConfiguration {
                        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                        format: st.format,
                        color_space: wgpu::SurfaceColorSpace::Auto,
                        width,
                        height,
                        present_mode: if style.vsync {
                            wgpu::PresentMode::AutoVsync
                        } else {
                            wgpu::PresentMode::AutoNoVsync
                        },
                        desired_maximum_frame_latency: 2,
                        alpha_mode: st.alpha,
                        view_formats: vec![],
                    },
                );
                st.size = Some((width, height));
                st.vsync = style.vsync;
            }
            let frame = match st.surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(f)
                | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
                _ => {
                    st.size = None;
                    return None;
                }
            };
            (st.format, frame)
        };
        let mut stats = FrameStats {
            width,
            height,
            ..Default::default()
        };
        self.ensure_scene(scene);
        let (rw, rh) = world_render_size(width, height, style.window_world_scale);
        self.ensure_targets(rw, rh, false, style.high_detail);
        let view = frame.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        let one = Style {
            supersample: 1,
            ..style.clone()
        };
        self.draw_frame(
            &mut enc,
            scene,
            camera,
            &one,
            rw,
            rh,
            [width, height],
            &view,
            format,
            &mut stats,
        );
        overlay(&self.device, &self.queue, &mut enc, &view);
        self.queue.submit([enc.finish()]);
        self.queue.present(frame);
        stats.total = t_all.elapsed();
        Some(stats)
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_frame(
        &mut self,
        enc: &mut wgpu::CommandEncoder,
        scene: &Scene,
        camera: &Camera,
        style: &Style,
        rw: u32,
        rh: u32,
        present: [u32; 2],
        final_view: &wgpu::TextureView,
        final_format: wgpu::TextureFormat,
        stats: &mut FrameStats,
    ) {
        let aspect = present[0] as f32 / present[1] as f32;
        let mut view = camera.view(aspect);
        let map_view = scene.overlay_active();
        let temporal = style.high_detail && !map_view;
        let index = if temporal {
            (self.temporal_frame & 1) as usize
        } else {
            0
        };
        const JITTER: [[f32; 2]; 8] = [
            [0.0, -0.167],
            [-0.25, 0.167],
            [0.25, -0.389],
            [-0.375, -0.056],
            [0.125, 0.278],
            [-0.125, -0.278],
            [0.375, 0.056],
            [-0.438, 0.389],
        ];
        let previous = self.history.filter(|(uid, rev, _, time)| {
            temporal
                && *uid == scene.uid
                && *rev == scene.ground_rev
                && (0.0..0.25).contains(&(scene.time - *time))
        });
        if temporal {
            let [x, y] = JITTER[(self.temporal_frame % 8) as usize];
            let offset = Vec3::new(2.0 * x / rw as f32, 2.0 * y / rh as f32, 0.0);
            view.view_proj = Mat4::from_translation(offset) * view.view_proj;
            view.inv_view_proj = view.view_proj.inverse();
        }
        self.history =
            temporal.then_some((scene.uid, scene.ground_rev, view.view_proj, scene.time));
        self.temporal_frame = self.temporal_frame.wrapping_add(1);
        use crate::calendar::Season;
        let cal = scene.calendar;
        let sun = cal
            .map_or(Vec3::from(style.sun), |c| Vec3::from(c.light()))
            .normalize();
        let wl = &scene.weather;
        let shadow_tone = cal.map_or(style.shadow_tone, |c| c.shadow_tone());
        // clouds put the hard shadows out
        let shadow_tone = if map_view {
            1.0
        } else {
            shadow_tone + (1.0 - shadow_tone) * wl.overcast.clamp(0.0, 1.0)
        };
        let mut tone = cal.map_or([1.0; 3], |c| c.tone());
        // a darker, cooler light under cloud, and the flash of lightning
        let oc = wl.overcast.clamp(0.0, 1.0);
        let dim = [1.0 - 0.28 * oc, 1.0 - 0.24 * oc, 1.0 - 0.14 * oc];
        for k in 0..3 {
            tone[k] *= dim[k];
        }
        let lit_windows = cal.map_or(0.0, |c| c.lit_windows());
        // 0 plain, 1 autumn, 2 spring, 3 summer (winter is the snow flag)
        let season_code = cal.map_or(0.0, |c| match c.season() {
            Season::Autumn => 1.0,
            Season::Spring => 2.0,
            Season::Summer => 3.0,
            Season::Winter => 0.0,
        });
        // Ground and vegetation have a nine-week transition, staggered locally in the shader.
        let season_blend = cal.map_or(1.0, |c| {
            let day = i32::from(c.day_of_year);
            let start = match c.season() {
                Season::Winter if day < 59 => -31,
                Season::Winter => 334,
                Season::Spring => 59,
                Season::Summer => 151,
                Season::Autumn => 243,
            };
            let t = ((day - start) as f32 / 63.0).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        });
        let snow_cover = if wl.active {
            wl.snow.clamp(0.0, 1.0)
        } else if cal.is_some_and(|c| c.season() == Season::Winter) {
            1.0
        } else {
            0.0
        };
        let snow = snow_cover > 0.04;
        let lamps = cal.map_or(0.0, |c| c.lamps());
        let (light_vp, texel, range) = light_matrix(scene, &view, sun, style.shadow_size);
        self.ensure_shadow(style.shadow_size);
        let edge_i = self.edge_pipeline_index(final_format);
        let fog_density = if map_view {
            0.0
        } else {
            wl.ground_fog.clamp(0.0, 1.0)
        };
        let sky_glow = sun.z.clamp(0.0, 0.35) / 0.35;
        let fog_tint = Vec3::new(0.53, 0.66, 0.78).lerp(Vec3::new(0.86, 0.89, 0.9), sky_glow)
            * Vec3::from(tone).lerp(Vec3::ONE, 0.16);
        let land = &scene.land;
        let field_x = (camera.target.x / 12.0).floor() - 18.0;
        let field_y = (camera.target.y / 12.0).floor() - 18.0;
        let weather_fade = if map_view {
            0.0
        } else {
            1.0 - ((camera.distance - 450.0) / 350.0).clamp(0.0, 1.0)
        };
        let rain = wl.rain.clamp(0.0, 1.0) * weather_fade;
        let snowing = wl.snowfall.clamp(0.0, 1.0) * weather_fade;
        // moving things for this frame
        let mut fi = scene.instances();
        if style.lod {
            // lamps farther than this are a few pixels tall: not worth drawing
            let eye = view.eye;
            fi.lamps
                .retain(|l| Vec3::from(l.pos).distance_squared(eye) < LAMP_FAR * LAMP_FAR);
        }
        let camera_volume = ClipVolume::new(view.view_proj);
        let light_volume = ClipVolume::new(light_vp);
        let casts_sun_shadows = sun.z > 0.03 && shadow_tone < 0.985;
        let night_lighting = if map_view {
            0.0
        } else {
            lamps * (1.0 - ((camera.distance - 520.0) / 440.0).clamp(0.0, 1.0))
        };
        let night_lighting =
            if night_lighting > 0.01 && !(fi.lamps.is_empty() && fi.cars.is_empty()) {
                self.local_lights.build(camera.target, &fi.lamps, &fi.cars);
                self.queue.write_texture(
                    self.light_texture.as_image_copy(),
                    self.local_lights.bytes(),
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(local_light::WIDTH * 16),
                        rows_per_image: None,
                    },
                    light_extent(),
                );
                night_lighting
            } else {
                0.0
            };
        let origin = self.local_lights.origin();
        // Adapt to the scene's light level without bringing up the night or pulsing on flashes.
        if style.high_detail && !map_view {
            let revision = scene.chunks.iter().fold(scene.ground_rev, |key, chunk| {
                key.rotate_left(9) ^ chunk.rev.wrapping_add(1)
            });
            if self.probe_key.is_none_or(|(uid, rev, time)| {
                uid != scene.uid || (rev != revision && (scene.time - time).abs() >= 4.0)
            }) {
                self.queue.write_texture(
                    self.probe_texture.as_image_copy(),
                    &crate::reflection::bake(scene),
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(probe_extent().width * 4),
                        rows_per_image: None,
                    },
                    probe_extent(),
                );
                self.probe_key = Some((scene.uid, revision, scene.time));
            }
        }
        // Smooth perceptual exposure across sun elevation, overcast storms, night, and flashes.
        let low_sun = 1.0 - ((sun.z - 0.05) / 0.40).clamp(0.0, 1.0);
        let flash_dip = wl.lightning[2].clamp(0.0, 1.0) * 0.16;
        let target_exposure = if map_view {
            1.0
        } else {
            (0.90 + oc * 0.12 + lamps * 0.26 + low_sun * 0.14 - flash_dip).clamp(0.76, 1.48)
        };
        if self.surface.is_some() && !map_view {
            self.adapted_exposure += (target_exposure - self.adapted_exposure) * 0.04;
        } else {
            self.adapted_exposure = target_exposure;
        }
        let cloud_tier = if map_view {
            0.0
        } else {
            f32::from(style.cloud_quality.min(3))
        };
        let bloom_strength = if map_view || !style.bloom {
            0.0
        } else {
            (0.36 + lamps * 0.28 + wl.lightning[2].clamp(0.0, 1.0) * 0.22).min(0.76)
        };
        let hdr_edr = f32::from(final_format == wgpu::TextureFormat::Rgba16Float && !map_view);
        let atmo_on = f32::from(style.atmospheric_lighting && !map_view);
        let globals = Globals {
            view_proj: view.view_proj.to_cols_array_2d(),
            light_vp: light_vp.to_cols_array_2d(),
            inv_view_proj: view.inv_view_proj.to_cols_array_2d(),
            previous_view_proj: previous.map_or(view.view_proj, |h| h.2).to_cols_array_2d(),
            eye: view.eye.extend(view.near).to_array(),
            fog: fog_tint.extend(fog_density).to_array(),
            terrain: [
                land.min_height(),
                (land.max_height() - land.min_height()).max(1.0),
                land.size().max(1.0).recip(),
                (land.n() as f32).recip(),
            ],
            local_lights: [
                origin[0],
                origin[1],
                night_lighting,
                f32::from(style.contact_shade && !map_view),
            ],
            resolve: [
                rw as f32 / present[0] as f32,
                rh as f32 / present[1] as f32,
                FOG_STRIDE as f32,
                style.high_detail as u8 as f32,
            ],
            sun: [sun.x, sun.y, sun.z, texel],
            ink: [
                style.ink[0] as f32 / 255.0,
                style.ink[1] as f32 / 255.0,
                style.ink[2] as f32 / 255.0,
                style.ink_width as f32,
            ],
            shade: [shadow_tone, 0.2 / range, season_blend, oc],
            screen: [
                rw as f32,
                rh as f32,
                2.0 * (camera.fov_deg.to_radians() * 0.5).tan() / rh as f32,
                scene.time,
            ],
            tone: [tone[0], tone[1], tone[2], lit_windows],
            look: [season_code, snow as u8 as f32, map_view as u8 as f32, lamps],
            wx: [snow_cover, wl.wet.clamp(0.0, 1.0), wl.wind[0], wl.wind[1]],
            precipitation: [rain, snowing, field_x, field_y],
            weather_flow: [
                wl.drift[0],
                wl.drift[1],
                wl.storm.clamp(0.0, 1.0),
                f32::from(style.tilt_shift),
            ],
            lightning: [
                wl.lightning[0],
                wl.lightning[1],
                if map_view { 0.0 } else { wl.lightning[2] },
                if map_view {
                    0.0
                } else {
                    style.ink_soft.clamp(0.0, 1.0)
                },
            ],
            temporal: [
                if previous.is_some() && wl.lightning[2] < 0.025 {
                    0.83
                } else {
                    0.0
                },
                if map_view {
                    0.0
                } else {
                    (lamps + wl.lightning[2]).clamp(0.0, 1.0)
                },
                if map_view { 1.0 } else { self.adapted_exposure },
                if map_view { 0.0 } else { 1.0 },
            ],
            seasons: [
                f32::from(cal.is_some()),
                wide_occlusion_on(),
                occlusion_on(),
                0.0,
            ],
            hdr_clouds: [cloud_tier, bloom_strength, hdr_edr, atmo_on],
            rock: scene
                .land
                .rock()
                .map_or_else(crate::rock::RockLook::no_rows, |r| r.rows()),
        };
        self.queue
            .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&globals));
        // map view mesh
        match scene.overlay_mesh() {
            Some((m, rev)) => {
                if !self
                    .overlay_gpu
                    .as_ref()
                    .is_some_and(|o| o.0 == scene.uid && o.1 == rev)
                {
                    let g = self.upload_mesh(m, "overlay");
                    self.overlay_gpu = Some((scene.uid, rev, g));
                }
            }
            None => self.overlay_gpu = None,
        }
        let [locos, coaches, hoppers, boxcars, trams, long_trams] = &mut fi.trains.sets;
        let [fire_engines, police, ambulances] = &mut fi.rigs;
        let [boat0, boat1, boat2, boat3, boat4] = &mut fi.fleet;
        let [prop0, prop1, prop2, prop3, prop4] = &mut fi.props;
        let mut sets: [&mut Vec<crate::instances::Instance>; 25] = [
            &mut fi.cars,
            &mut fi.puffs,
            &mut fi.people,
            &mut fi.lamps,
            locos,
            coaches,
            hoppers,
            boxcars,
            trams,
            long_trams,
            fire_engines,
            police,
            ambulances,
            &mut fi.flames,
            &mut fi.water,
            boat0,
            boat1,
            boat2,
            boat3,
            boat4,
            prop0,
            prop1,
            prop2,
            prop3,
            prop4,
        ];
        for (set, template) in sets.iter_mut().zip(&self.templates) {
            let casts = casts_sun_shadows && template.mesh.cast.is_some();
            set.retain(|inst| {
                let pos = Vec3::from(inst.pos);
                let reach = Vec3::splat(template.radius * inst.scale.abs());
                camera_volume.intersects(pos - reach, pos + reach)
                    || (casts && light_volume.intersects(pos - reach, pos + reach))
            });
        }
        for (k, set) in sets.iter().enumerate() {
            if set.is_empty() {
                continue;
            }
            let need = set.len();
            if self.inst_bufs[k].as_ref().is_none_or(|b| b.1 < need) {
                let cap = need.next_power_of_two().max(256);
                let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instances"),
                    size: (cap * crate::instances::INSTANCE_BYTES) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.inst_bufs[k] = Some((buf, cap));
            }
            self.queue.write_buffer(
                &self.inst_bufs[k].as_ref().unwrap().0,
                0,
                bytemuck::cast_slice(set.as_slice()),
            );
        }
        let shadow = self.shadow.as_ref().unwrap();
        // At map scale a shadow texel is smaller than a screen pixel. Use the cheaper
        // lookup there, and soften the visible steps at street level.
        let world_per_pixel = globals.screen[2] * camera.distance;
        let compare = if world_per_pixel < 1.5 {
            &self.compare_near
        } else {
            &self.compare
        };
        let gpu = self.scene.as_ref().unwrap();
        let terrain_entries = [
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(&gpu.fog_terrain),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(&self.fog_sampler),
            },
        ];
        let cloud_entries = [
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::TextureView(&self.cloud_view),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::Sampler(&self.cloud_sampler),
            },
        ];
        let group0 = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout: &self.layout0,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&shadow.view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(compare),
                },
                terrain_entries[0].clone(),
                terrain_entries[1].clone(),
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&self.light_view),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&self.probe_view),
                },
                cloud_entries[0].clone(),
                cloud_entries[1].clone(),
            ],
        });
        // the shadow pass writes the shadow map, so it binds a stand-in for reading
        let group0_shadow = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals (shadow pass)"),
            layout: &self.layout0,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniforms.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&self.dummy_shadow),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.compare),
                },
                terrain_entries[0].clone(),
                terrain_entries[1].clone(),
                wgpu::BindGroupEntry {
                    binding: 5,
                    resource: wgpu::BindingResource::TextureView(&self.light_view),
                },
                wgpu::BindGroupEntry {
                    binding: 6,
                    resource: wgpu::BindingResource::TextureView(&self.probe_view),
                },
                cloud_entries[0].clone(),
                cloud_entries[1].clone(),
            ],
        });
        let tg = self.targets.as_ref().unwrap();
        // per chunk: the far form when it is small on screen
        let lod_share = if style.high_detail {
            LOD_FAR_SHARE
        } else {
            LOD_FAR_SHARE.max(0.9 / rh.max(400) as f32)
        };
        let is_far = |c: &GpuChunk| -> bool {
            if !style.lod || c.far.is_none() {
                return false;
            }
            let vp = &view.view_proj;
            let mid = (c.lo + c.hi) * 0.5;
            let p0 = *vp * mid.extend(1.0);
            if p0.w <= 1e-4 {
                return true;
            }
            let mut best = 0.0f32;
            for d in [Vec3::new(16.0, 0.0, 0.0), Vec3::new(0.0, 16.0, 0.0)] {
                let p1 = *vp * (mid + d).extend(1.0);
                if p1.w <= 1e-4 {
                    continue;
                }
                let dx = (p1.x / p1.w - p0.x / p0.w) * aspect;
                let dy = p1.y / p1.w - p0.y / p0.w;
                best = best.max((dx * dx + dy * dy).sqrt());
            }
            // best is the NDC length of 16 m (frame height is 2)
            best / 32.0 < lod_share
        };
        // Include the largest leaf displacement from sway() in both passes.
        let sway = Vec3::new(wl.wind[0].abs(), wl.wind[1].abs(), 0.0) * 0.0675;
        let visible_main: Vec<(&GpuMesh, bool)> = gpu
            .chunks
            .iter()
            .filter(|c| camera_volume.intersects(c.lo - sway, c.hi + sway))
            .map(|c| {
                let far = is_far(c);
                (pick(c, far), far)
            })
            .collect();
        let visible_light: Vec<&GpuMesh> = gpu
            .chunks
            .iter()
            .filter(|c| casts_sun_shadows && light_volume.intersects(c.lo - sway, c.hi + sway))
            .map(|c| pick(c, is_far(c)))
            .collect();
        stats.chunks_total = gpu.chunks.len();
        stats.chunks_drawn = visible_main.len();
        stats.chunks_far = visible_main.iter().filter(|m| m.1).count();

        if casts_sun_shadows {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &shadow.view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.shadow_pipeline);
            pass.set_bind_group(0, Some(&group0_shadow), &[]);
            for m in &visible_light {
                if let Some(ib) = &m.cast {
                    pass.set_vertex_buffer(0, m.vb.slice(..));
                    pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    pass.draw_indexed(0..m.n_cast, 0, 0..1);
                }
            }
            pass.set_pipeline(&self.shadow_inst_pipeline);
            pass.set_bind_group(0, Some(&group0_shadow), &[]);
            for (k, set) in sets.iter().enumerate() {
                let (Some((ib, _)), Some(ci)) = (&self.inst_bufs[k], &self.templates[k].mesh.cast)
                else {
                    continue;
                };
                if set.is_empty() {
                    continue;
                }
                pass.set_vertex_buffer(0, self.templates[k].mesh.vb.slice(..));
                pass.set_vertex_buffer(1, ib.slice(..));
                pass.set_index_buffer(ci.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(0..self.templates[k].mesh.n_cast, 0, 0..set.len() as u32);
            }
        }
        {
            let mut base = [
                scene.base[0] as f64 / 255.0,
                scene.base[1] as f64 / 255.0,
                scene.base[2] as f64 / 255.0,
            ];
            if map_view {
                let lum = base[0] * 0.3 + base[1] * 0.59 + base[2] * 0.11;
                for c in &mut base {
                    *c = lum + (*c - lum) * 0.12;
                }
            } else if snow_cover > 0.6 {
                base = [236.0 / 255.0, 241.0 / 255.0, 247.0 / 255.0];
            } else {
                let next = season_ground(base, season_code);
                // Shader season codes run winter, autumn, spring, summer.
                let previous = if season_code == 0.0 {
                    season_ground(base, 1.0)
                } else if season_code == 1.0 {
                    season_ground(base, 3.0)
                } else if season_code == 2.0 {
                    base
                } else {
                    season_ground(base, 2.0)
                };
                base = std::array::from_fn(|i| {
                    previous[i] + (next[i] - previous[i]) * f64::from(season_blend)
                });
            }
            let to_lin = |c: f64| {
                if map_view {
                    c
                } else {
                    c.clamp(0.0, 1.0).powf(2.2)
                }
            };
            let clear = wgpu::Color {
                r: to_lin(base[0] * tone[0] as f64),
                g: to_lin(base[1] * tone[1] as f64),
                b: to_lin(base[2] * tone[2] as f64),
                a: 1.0,
            };
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &tg.colour,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(clear),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                    Some(wgpu::RenderPassColorAttachment {
                        view: &tg.aux,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: AUX_FAR_BITS,
                                g: 0.0,
                                b: 0.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &tg.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.main_pipeline);
            pass.set_bind_group(0, Some(&group0), &[]);
            let mut draw = |m: &GpuMesh, stats: &mut FrameStats| {
                pass.set_vertex_buffer(0, m.vb.slice(..));
                for (ib, n) in [(&m.plain, m.n_plain), (&m.cast, m.n_cast)] {
                    if let Some(ib) = ib {
                        pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..n, 0, 0..1);
                        stats.draw_calls += 1;
                        stats.triangles += n as usize / 3;
                    }
                }
            };
            draw(&gpu.ground, stats);
            for (m, _) in &visible_main {
                draw(m, stats);
            }
            if let Some((_, _, om)) = &self.overlay_gpu {
                draw(om, stats);
            }
            pass.set_pipeline(&self.inst_pipeline);
            pass.set_bind_group(0, Some(&group0), &[]);
            for (k, set) in sets.iter().enumerate() {
                let Some((ib, _)) = &self.inst_bufs[k] else {
                    continue;
                };
                if set.is_empty() {
                    continue;
                }
                let t = &self.templates[k].mesh;
                pass.set_vertex_buffer(0, t.vb.slice(..));
                pass.set_vertex_buffer(1, ib.slice(..));
                for (ix, n) in [(&t.plain, t.n_plain), (&t.cast, t.n_cast)] {
                    if let Some(ix) = ix {
                        pass.set_index_buffer(ix.slice(..), wgpu::IndexFormat::Uint32);
                        pass.draw_indexed(0..n, 0, 0..set.len() as u32);
                        stats.draw_calls += 1;
                        stats.triangles += n as usize / 3 * set.len();
                    }
                }
            }
            if rain.max(snowing) > 0.01 {
                pass.set_pipeline(&self.precipitation_pipeline);
                pass.set_bind_group(0, Some(&group0), &[]);
                // Intensity controls
                // visibility while the grid keeps sites anchored to the world.
                pass.draw(0..6, 0..36 * 36 * 12);
            }
        }
        if !map_view && (fog_density > 0.005 || (oc > 0.08 && style.cloud_quality > 0)) {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("fog and cloud volume"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &tg.fog_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.fog_pipeline);
            pass.set_bind_group(0, Some(&group0), &[]);
            pass.set_bind_group(1, Some(&tg.edge_group), &[]);
            pass.draw(0..3, 0..1);
        }
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("HDR world resolve"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &tg.resolved[index],
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.resolve_pipeline);
            pass.set_bind_group(0, Some(&group0), &[]);
            pass.set_bind_group(1, Some(&tg.edge_group), &[]);
            pass.set_bind_group(2, Some(&tg.fog_composite[index]), &[]);
            pass.draw(0..3, 0..1);
        }
        if bloom_strength > 0.001 {
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("bloom prefilter"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &tg.bloom_mips[0],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.bloom_prefilter_pipeline);
                pass.set_bind_group(0, Some(&group0), &[]);
                pass.set_bind_group(1, Some(&tg.bloom_prefilter_bg[index]), &[]);
                pass.draw(0..3, 0..1);
            }
            for k in 0..3 {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("bloom downsample"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &tg.bloom_mips[k + 1],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.bloom_down_pipeline);
                pass.set_bind_group(0, Some(&group0), &[]);
                pass.set_bind_group(1, Some(&tg.bloom_down_bg[k]), &[]);
                pass.draw(0..3, 0..1);
            }
            for k in (0..3).rev() {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("bloom upsample"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &tg.bloom_mips[k],
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.bloom_up_pipeline);
                pass.set_bind_group(0, Some(&group0), &[]);
                pass.set_bind_group(1, Some(&tg.bloom_up_bg[k]), &[]);
                pass.draw(0..3, 0..1);
            }
        }
        {
            let present_bg = if bloom_strength > 0.001 {
                &tg.present[index]
            } else {
                &tg.present_no_bloom[index]
            };
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("tone map and present world"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: final_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.edge_pipelines[edge_i].1);
            pass.set_bind_group(0, Some(&group0), &[]);
            pass.set_bind_group(1, Some(present_bg), &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

fn world_render_size(width: u32, height: u32, scale: f32) -> (u32, u32) {
    let scale = if scale.is_finite() {
        scale.clamp(0.5, 1.0)
    } else {
        1.0
    };
    (
        (width as f32 * scale).round().max(1.0) as u32,
        (height as f32 * scale).round().max(1.0) as u32,
    )
}

fn probe_extent() -> wgpu::Extent3d {
    wgpu::Extent3d {
        width: crate::reflection::GRID * crate::reflection::DIRECTIONS,
        height: crate::reflection::GRID,
        depth_or_array_layers: 1,
    }
}

fn light_extent() -> wgpu::Extent3d {
    wgpu::Extent3d {
        width: local_light::WIDTH,
        height: local_light::HEIGHT,
        depth_or_array_layers: 1,
    }
}

fn fullscreen_pipeline(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    fragment: &str,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    fullscreen_pipeline_inner(device, module, layout, fragment, format, None)
}

fn fullscreen_pipeline_blended(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    fragment: &str,
    format: wgpu::TextureFormat,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    fullscreen_pipeline_inner(device, module, layout, fragment, format, Some(blend))
}

fn fullscreen_pipeline_inner(
    device: &wgpu::Device,
    module: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    fragment: &str,
    format: wgpu::TextureFormat,
    blend: Option<wgpu::BlendState>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(fragment),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module,
            entry_point: Some("vs_full"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module,
            entry_point: Some(fragment),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// World-space clip planes. Reject a chunk only when its entire bounds miss one plane.
struct ClipVolume([Vec4; 6]);

impl ClipVolume {
    fn new(vp: Mat4) -> Self {
        let [x, y, z, w] = vp.transpose().to_cols_array_2d().map(Vec4::from_array);
        // wgpu depth spans 0 to w. Keep near-plane intersections even when some corners
        // extend behind the eye.
        Self([w + x, w - x, w + y, w - y, z, w - z])
    }

    fn intersects(&self, lo: Vec3, hi: Vec3) -> bool {
        self.0.iter().all(|plane| {
            let n = plane.truncate();
            let corner = Vec3::select(n.cmpge(Vec3::ZERO), hi, lo);
            n.dot(corner) + plane.w >= -0.001
        })
    }
}

/// Orthographic light matrix that covers the ground the camera sees (inside the map) up to
/// building height. Returns it with the texel size in metres and the depth range in metres.
fn light_matrix(scene: &Scene, view: &View, sun: Vec3, size: u32) -> (Mat4, f32, f32) {
    let lim = (-100.0, scene.size + 100.0);
    let mut pts: Vec<Vec3> = Vec::new();
    for (x, y) in [
        (-1.0, -1.0),
        (1.0, -1.0),
        (1.0, 1.0),
        (-1.0, 1.0),
        (0.0, -1.0),
        (0.0, 1.0),
    ] {
        let near = view.inv_view_proj * Vec4::new(x, y, 0.0, 1.0);
        let far = view.inv_view_proj * Vec4::new(x, y, 1.0, 1.0);
        let (a, b) = (near.truncate() / near.w, far.truncate() / far.w);
        let dir = (b - a).normalize();
        let t = if dir.z < -0.02 {
            crate::camera::ray_ground(a, dir, view.far, &scene.land).unwrap_or(view.far)
        } else {
            view.far
        };
        let p = a + dir * t;
        let (px, py) = (p.x.clamp(lim.0, lim.1), p.y.clamp(lim.0, lim.1));
        pts.push(Vec3::new(px, py, scene.land.height(px, py)));
    }
    let (hmin, hmax) = pts
        .iter()
        .fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.z), b.max(p.z)));
    // on hills the ground between the sampled points can bulge a little either way
    let slack = if scene.land.is_flat() { 0.0 } else { 8.0 };
    let zlo = hmin - slack;
    let camera = ClipVolume::new(view.view_proj);
    let typical_top = hmax + slack + 70.0;
    let zhi = scene
        .chunks
        .iter()
        .filter(|chunk| chunk.hi.z > typical_top && camera.intersects(chunk.lo, chunk.hi))
        .fold(typical_top, |height, chunk| height.max(chunk.hi.z));
    let mut corners = Vec::new();
    for p in &pts {
        corners.push(Vec3::new(p.x, p.y, zlo));
        corners.push(Vec3::new(p.x, p.y, zhi));
    }
    let centre = corners.iter().fold(Vec3::ZERO, |a, b| a + *b) / corners.len() as f32;
    let lv = Mat4::look_at_rh(centre + sun * 3000.0, centre, Vec3::Z);
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    for c in &corners {
        let p = lv.transform_point3(*c);
        lo = lo.min(p);
        hi = hi.max(p);
    }
    let extent = ((hi.x - lo.x).max(hi.y - lo.y) / 2.0) * 1.03 + 6.0;
    // Hold texel size through small camera changes so the world-space snap is stable.
    let half = 2.0_f32.powf((extent.log2() * 12.0).ceil() / 12.0);
    let texel = 2.0 * half / size as f32;
    let anchor = lv.transform_point3(Vec3::ZERO);
    let snap = |middle: f32, origin: f32| ((middle - origin) / texel).round() * texel + origin;
    let cx = snap((hi.x + lo.x) / 2.0, anchor.x);
    let cy = snap((hi.y + lo.y) / 2.0, anchor.y);
    // An offscreen tower can cast into the view. Extend only the depth of the
    // shadow map toward upstream casters, keeping its ground resolution fixed.
    let mut near_z = hi.z + 120.0;
    let right = lv.row(0).truncate();
    let up = lv.row(1).truncate();
    for chunk in &scene.chunks {
        let upstream = Vec3::select(sun.cmpge(Vec3::ZERO), chunk.hi, chunk.lo);
        let depth = sun.dot(upstream) + lv.w_axis.z;
        if depth <= near_z {
            continue;
        }
        let midpoint = (chunk.hi + chunk.lo) * 0.5;
        let extent = (chunk.hi - chunk.lo) * 0.5;
        let centre = lv.transform_point3(midpoint);
        if (centre.x - cx).abs() <= half + right.abs().dot(extent)
            && (centre.y - cy).abs() <= half + up.abs().dot(extent)
        {
            near_z = depth + 1.0;
        }
    }
    let (near, far) = (-near_z, -lo.z + 120.0);
    let proj = Mat4::orthographic_rh(cx - half, cx + half, cy - half, cy + half, near, far);
    (proj * lv, texel, far - near)
}

/// The wide occlusion band is on unless the smoke picture switch `URBAN_SPRAWL_SMOKE_WIDE_AO=0`
/// turns it off, so one view can be shown with and without it.
/// All screen space occlusion (contact, near and wide) is on unless the picture switch
/// `URBAN_SPRAWL_SMOKE_AO=0` turns it off, for matched on and off pictures.
fn occlusion_on() -> f32 {
    static ON: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var("URBAN_SPRAWL_SMOKE_AO").is_ok_and(|v| v == "0") {
            0.0
        } else {
            1.0
        }
    })
}

fn wide_occlusion_on() -> f32 {
    static ON: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if std::env::var("URBAN_SPRAWL_SMOKE_WIDE_AO").is_ok_and(|v| v == "0")
            || std::env::var("URBAN_SPRAWL_SMOKE_AO").is_ok_and(|v| v == "0")
        {
            0.0
        } else {
            1.0
        }
    })
}

#[cfg(test)]
mod clip_tests {
    use super::*;

    #[test]
    fn rejects_chunks_outside_depth_and_keeps_near_plane_intersections() {
        let projection = Mat4::perspective_rh(45.0_f32.to_radians(), 1.0, 1.0, 20.0);
        let volume = ClipVolume::new(projection);
        assert!(!volume.intersects(Vec3::new(-1.0, -1.0, 1.0), Vec3::new(1.0, 1.0, 2.0)));
        assert!(!volume.intersects(Vec3::new(-1.0, -1.0, -30.0), Vec3::new(1.0, 1.0, -22.0)));
        assert!(!volume.intersects(Vec3::new(9.0, -1.0, -4.0), Vec3::new(10.0, 1.0, 1.0)));
        assert!(volume.intersects(Vec3::new(-1.0, -1.0, -2.0), Vec3::new(1.0, 1.0, 1.0)));
    }
    #[test]
    fn offscreen_caster_keeps_its_shadow_and_ground_resolution() {
        let target = Vec3::new(1500.0, 1500.0, 0.0);
        let sun = Vec3::new(0.8, 0.0, 0.6);
        let view = Camera::framing(target, 100.0, 1.0, 0.0, 90.0).view(1.0);
        let mut scene = Scene::dynamic(3000.0, Mesh::default(), target);
        let (_, texel, _) = light_matrix(&scene, &view, sun, 2048);
        let roof = target + sun * 500.0;
        let lo = Vec3::new(roof.x - 5.0, roof.y - 5.0, 0.0);
        let hi = roof + Vec3::new(5.0, 5.0, 0.0);
        assert!(!ClipVolume::new(view.view_proj).intersects(lo, hi));
        scene.chunks.push(crate::scene::Chunk {
            lo,
            hi,
            rev: 0,
            mesh: Mesh::default(),
            far: None,
        });
        let (matrix, caster_texel, _) = light_matrix(&scene, &view, sun, 2048);
        let clip = matrix.transform_point3(roof);
        assert!(clip.x.abs() < 1.0 && clip.y.abs() < 1.0);
        assert!((0.0..=1.0).contains(&clip.z), "roof depth {}", clip.z);
        assert_eq!(texel, caster_texel);
    }
}
