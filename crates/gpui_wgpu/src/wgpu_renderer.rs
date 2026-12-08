use crate::{CompositorGpuHint, DeviceErrorState, WgpuAtlas, WgpuContext};
use anyhow::{Context as _, Result};
use bytemuck::{Pod, Zeroable};
use gpui::{
    AtlasTextureId, BackdropBlur, BackdropBlurPlan, Bounds, DevicePixels, GpuSpecs, LayerComposite,
    MAX_LAYER_MASK_STOPS, OffscreenLayer, PaintedPath, PrimitiveBatch, ScaledPixels, Scene,
    SceneBatch, Size, get_gamma_correction_ratios, quad_depth, quad_depth_scale,
};
use gpui_util::collections::FxHashMap;
use log::warn;
#[cfg(not(target_family = "wasm"))]
use raw_window_handle::{HasDisplayHandle, HasWindowHandle};
use smallvec::SmallVec;
use std::cell::RefCell;
use std::num::NonZeroU64;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

const MAX_INSTANCE_BUFFER_SIZE: u64 = 256 * 1024 * 1024;

const INSTANCE_TEXTURE_TEXEL_SIZE: u64 = 16;

/// Shader variant for backends with storage buffer support.
const STORAGE_BUFFER_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
);

/// Shader variant for adapters without storage buffers (WebGL2 and some OpenGL ES drivers).
const WEBGL_SHADERS: &str = concat!(
    include_str!("shaders.wgsl"),
    include_str!("shaders_webgl.wgsl"),
);

/// Subpixel text rendering requires dual-source blending, so it gets its own variants.
const SUBPIXEL_STORAGE_BUFFER_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders.wgsl"),
    include_str!("shaders_storage.wgsl"),
    include_str!("shaders_subpixel.wgsl"),
);

const SUBPIXEL_WEBGL_SHADERS: &str = concat!(
    "enable dual_source_blending;\n",
    include_str!("shaders.wgsl"),
    include_str!("shaders_webgl.wgsl"),
    include_str!("shaders_subpixel.wgsl"),
);

fn least_common_multiple(left: u64, right: u64) -> u64 {
    let mut first = left;
    let mut second = right;
    while second != 0 {
        let remainder = first % second;
        first = second;
        second = remainder;
    }
    left / first * right
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalParams {
    viewport_size: [f32; 2],
    path_paint_base: u32,
    path_curve_base: u32,
    depth_scale: f32,
    quad_count: u32,
    premultiplied_alpha: u32,
    /// Whether the opaque pass drew the opaque rectangles, so the quad pass skips
    /// them; not in a pass with a backdrop blur (Astryx patch R2).
    opaque_prepass: u32,
    /// Where the target's top-left pixel is in the window's device pixels.
    origin: [f32; 2],
    pad2: [u32; 2],
}

const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

struct DepthTexture {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PodBounds {
    origin: [f32; 2],
    size: [f32; 2],
}

impl From<Bounds<ScaledPixels>> for PodBounds {
    fn from(bounds: Bounds<ScaledPixels>) -> Self {
        Self {
            origin: [bounds.origin.x.0, bounds.origin.y.0],
            size: [bounds.size.width.0, bounds.size.height.0],
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SurfaceParams {
    bounds: PodBounds,
    content_mask: PodBounds,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GammaParams {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    _pad: u32,
}

pub struct WgpuSurfaceConfig {
    pub size: Size<DevicePixels>,
    pub transparent: bool,
    /// Preferred presentation mode. When `Some`, the renderer will use this
    /// mode if supported by the surface, falling back to `Fifo`.
    /// When `None`, defaults to `Fifo` (VSync).
    ///
    /// Mobile platforms may prefer `Mailbox` (triple-buffering) to avoid
    /// blocking in `get_current_texture()` during lifecycle transitions.
    pub preferred_present_mode: Option<wgpu::PresentMode>,
}

struct WgpuPipelines {
    quads: wgpu::RenderPipeline,
    opaque_quads: wgpu::RenderPipeline,
    shadows: wgpu::RenderPipeline,
    path_tiles: wgpu::RenderPipeline,
    underlines: wgpu::RenderPipeline,
    mono_sprites: wgpu::RenderPipeline,
    subpixel_sprites: Option<wgpu::RenderPipeline>,
    poly_sprites: wgpu::RenderPipeline,
    #[allow(dead_code)]
    surfaces: wgpu::RenderPipeline,
    layer_composite: wgpu::RenderPipeline,
    layer_blur: wgpu::RenderPipeline,
    premultiplied_alpha: bool,
}

/// One frame allocation of instance data, ready to bind.
struct InstanceBinding {
    bind_group: wgpu::BindGroup,
    /// Index of the allocation's first instance within the bound data. Always
    /// zero on the storage-buffer path, where the binding offset already
    /// positions the array; on the texture path the shader indexes the
    /// shared instance texture absolutely, so draws must offset their
    /// instance (or vertex) ranges by this value.
    first_instance: u32,
}

struct PathTileBinding {
    tiles: InstanceBinding,
    paint_base: u32,
    curve_base: u32,
}

/// Where one array of instance data was written this frame.
struct InstanceAllocation {
    offset: u64,
    size: u64,
    first_instance: u32,
}

struct InstanceBindings {
    quads: InstanceBinding,
    shadows: InstanceBinding,
    path_tiles: PathTileBinding,
    underlines: InstanceBinding,
    monochrome_sprites: InstanceBinding,
    subpixel_sprites: InstanceBinding,
    polychrome_sprites: InstanceBinding,
}

struct WgpuBindGroupLayouts {
    globals: wgpu::BindGroupLayout,
    instances: wgpu::BindGroupLayout,
    path_tiles: wgpu::BindGroupLayout,
    texture: wgpu::BindGroupLayout,
    surfaces: wgpu::BindGroupLayout,
    layer: wgpu::BindGroupLayout,
}

/// Shared GPU context reference, used to coordinate device recovery across multiple windows.
pub type GpuContext = Rc<RefCell<Option<WgpuContext>>>;

enum InstanceData {
    Storage(wgpu::Buffer),
    // Used when storage buffers are unavailable. A uint texture keeps the records available to
    // both shader stages while preserving integer and floating-point bit patterns exactly.
    Texture {
        texture: wgpu::Texture,
        view: wgpu::TextureView,
        width: u32,
        height: u32,
    },
}

/// GPU resources that must be dropped together during device recovery.
struct WgpuResources {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    pipelines: WgpuPipelines,
    bind_group_layouts: WgpuBindGroupLayouts,
    atlas_sampler: wgpu::Sampler,
    atlas_texture_bind_groups: FxHashMap<AtlasTextureId, CachedTextureBindGroup>,
    globals_buffer: wgpu::Buffer,
    globals_bind_group: wgpu::BindGroup,
    instance_data: InstanceData,
    /// Bound for a layer's painted mask when it has none.
    layer_mask_placeholder: wgpu::TextureView,
}

struct CachedTextureBindGroup {
    texture_generation: u64,
    bind_group: wgpu::BindGroup,
}

struct WgpuRendererCore {
    resources: WgpuResources,
    atlas: Arc<WgpuAtlas>,
    gamma_offset: u64,
    instance_data_capacity: u64,
    max_instance_data_size: u64,
    instance_data_alignment: u64,
    uses_texture_instance_data: bool,
    rendering_params: RenderingParameters,
    is_bgr: bool,
    dual_source_blending: bool,
    transient_attachments: bool,
    adapter_info: wgpu::AdapterInfo,
    depth_texture: Option<DepthTexture>,
    /// Textures for offscreen layers, kept between frames (Astryx patch R3).
    layer_pool: LayerTexturePool,
    /// The format of the target, which layers' textures share.
    layer_format: wgpu::TextureFormat,
    /// Read by the headless renderer to create its render target.
    #[cfg(all(
        not(target_family = "wasm"),
        any(test, feature = "bench-support", feature = "test-support")
    ))]
    target_format: wgpu::TextureFormat,
    max_texture_size: u32,
}

/// GPU resources of a windowed renderer. A surface is only ever configured against the
/// device that owns `core`, so it cannot outlive it: there is no surface-only state.
enum RendererState {
    /// Frames can be drawn.
    Ready {
        surface: wgpu::Surface<'static>,
        core: WgpuRendererCore,
    },
    /// The native surface is gone (Android `TerminateWindow`, browser context loss) but
    /// the device, pipelines, and atlas remain so `replace_surface` can resume without
    /// re-uploading cached textures.
    Unconfigured { core: WgpuRendererCore },
    /// Released by `destroy`, or dropped for a device recovery that has not succeeded yet.
    Released,
}

pub struct WgpuRenderer {
    /// Shared GPU context for device recovery coordination (unused on WASM).
    #[allow(dead_code)]
    context: Option<GpuContext>,
    /// Compositor GPU hint for adapter selection (unused on WASM).
    #[allow(dead_code)]
    compositor_gpu: Option<CompositorGpuHint>,
    state: RendererState,
    surface_config: wgpu::SurfaceConfiguration,
    atlas: Arc<WgpuAtlas>,
    transparent_alpha_mode: wgpu::CompositeAlphaMode,
    opaque_alpha_mode: wgpu::CompositeAlphaMode,
    max_texture_size: u32,
    is_bgr: bool,
    failed_frame_count: u32,
    device_errors: Arc<DeviceErrorState>,
    observed_error_generation: u64,
    last_surface_error: Option<String>,
    needs_redraw: bool,
}

impl WgpuRenderer {
    fn core(&self) -> Option<&WgpuRendererCore> {
        match &self.state {
            RendererState::Ready { core, .. } | RendererState::Unconfigured { core } => Some(core),
            RendererState::Released => None,
        }
    }

    fn core_mut(&mut self) -> Option<&mut WgpuRendererCore> {
        match &mut self.state {
            RendererState::Ready { core, .. } | RendererState::Unconfigured { core } => Some(core),
            RendererState::Released => None,
        }
    }

    /// Creates a new WgpuRenderer from raw window handles.
    ///
    /// The `gpu_context` is a shared reference that coordinates GPU context across
    /// multiple windows. The first window to create a renderer will initialize the
    /// context; subsequent windows will share it.
    ///
    /// # Safety
    /// The caller must ensure that the window handle remains valid for the lifetime
    /// of the returned renderer.
    #[cfg(not(target_family = "wasm"))]
    pub fn new<W>(
        gpu_context: GpuContext,
        window: &W,
        config: WgpuSurfaceConfig,
        compositor_gpu: Option<CompositorGpuHint>,
    ) -> anyhow::Result<Self>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let target = wgpu::SurfaceTargetUnsafe::RawHandle {
            // Fall back to the display handle already provided via InstanceDescriptor::display.
            raw_display_handle: None,
            raw_window_handle: window_handle.as_raw(),
        };

        // Use the existing context's instance if available, otherwise create a new one.
        // The surface must be created with the same instance that will be used for
        // adapter selection, otherwise wgpu will panic.
        let instance = gpu_context
            .borrow()
            .as_ref()
            .map(|ctx| ctx.instance.clone())
            .unwrap_or_else(|| WgpuContext::instance(Some(Box::new(window.clone()))));

        // Safety: The caller guarantees that the window handle is valid for the
        // lifetime of this renderer. In practice, the RawWindow struct is created
        // from the native window handles and the surface is dropped before the window.
        let surface = unsafe {
            instance
                .create_surface_unsafe(target)
                .map_err(|e| anyhow::anyhow!("Failed to create surface: {e}"))?
        };

        let mut ctx_ref = gpu_context.borrow_mut();
        let surface_configured = ctx_ref.is_none();
        let context = match ctx_ref.as_mut() {
            Some(context) => {
                context.check_compatible_with_surface(&surface)?;
                context
            }
            None => ctx_ref.insert(WgpuContext::new(
                instance,
                &surface,
                &config,
                compositor_gpu,
            )?),
        };

        let atlas = Arc::new(WgpuAtlas::from_context(context));

        Self::new_internal(
            Some(Rc::clone(&gpu_context)),
            context,
            surface,
            config,
            surface_configured,
            compositor_gpu,
            atlas,
        )
    }

    #[cfg(target_family = "wasm")]
    pub fn new_from_canvas(
        context: &WgpuContext,
        canvas: &web_sys::HtmlCanvasElement,
        config: WgpuSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let surface = context
            .instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .map_err(|e| anyhow::anyhow!("Failed to create surface: {e}"))?;
        Self::new_from_surface(context, surface, config)
    }

    #[cfg(target_family = "wasm")]
    #[allow(clippy::arc_with_non_send_sync)]
    pub fn new_from_surface(
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
    ) -> anyhow::Result<Self> {
        let atlas = Arc::new(WgpuAtlas::from_context(context));
        Self::new_internal(None, context, surface, config, false, None, atlas)
    }

    /// Returns the surface configuration for `config`, along with the transparent and
    /// opaque alpha modes that the surface supports.
    pub(crate) fn surface_configuration(
        surface: &wgpu::Surface<'_>,
        adapter: &wgpu::Adapter,
        device: &wgpu::Device,
        config: &WgpuSurfaceConfig,
    ) -> anyhow::Result<(
        wgpu::SurfaceConfiguration,
        wgpu::CompositeAlphaMode,
        wgpu::CompositeAlphaMode,
    )> {
        let surface_caps = surface.get_capabilities(adapter);
        let preferred_formats = [
            wgpu::TextureFormat::Bgra8Unorm,
            wgpu::TextureFormat::Rgba8Unorm,
        ];
        let surface_format = preferred_formats
            .iter()
            .find(|f| surface_caps.formats.contains(f))
            .copied()
            .or_else(|| {
                surface_caps
                    .formats
                    .iter()
                    .find(|format| !format.has_srgb_suffix())
                    .copied()
            })
            .or_else(|| surface_caps.formats.first().copied())
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Surface reports no supported texture formats for adapter {:?}",
                    adapter.get_info().name
                )
            })?;

        let pick_alpha_mode =
            |preferences: &[wgpu::CompositeAlphaMode]| -> anyhow::Result<wgpu::CompositeAlphaMode> {
                preferences
                    .iter()
                    .find(|p| surface_caps.alpha_modes.contains(p))
                    .copied()
                    .or_else(|| surface_caps.alpha_modes.first().copied())
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Surface reports no supported alpha modes for adapter {:?}",
                            adapter.get_info().name
                        )
                    })
            };

        let transparent_alpha_mode = pick_alpha_mode(&[
            wgpu::CompositeAlphaMode::PreMultiplied,
            wgpu::CompositeAlphaMode::Inherit,
        ])?;

        let opaque_alpha_mode = pick_alpha_mode(&[
            wgpu::CompositeAlphaMode::Opaque,
            wgpu::CompositeAlphaMode::Inherit,
        ])?;

        let alpha_mode = if config.transparent {
            transparent_alpha_mode
        } else {
            opaque_alpha_mode
        };

        let max_texture_size = device.limits().max_texture_dimension_2d;

        let requested_width = config.size.width.0 as u32;
        let requested_height = config.size.height.0 as u32;
        let clamped_width = requested_width.min(max_texture_size);
        let clamped_height = requested_height.min(max_texture_size);

        if clamped_width != requested_width || clamped_height != requested_height {
            warn!(
                "Requested surface size ({}, {}) exceeds maximum texture dimension {}. \
                 Clamping to ({}, {}). Window content may not fill the entire window.",
                requested_width, requested_height, max_texture_size, clamped_width, clamped_height
            );
        }

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: clamped_width.max(1),
            height: clamped_height.max(1),
            present_mode: config
                .preferred_present_mode
                .filter(|mode| surface_caps.present_modes.contains(mode))
                .unwrap_or(wgpu::PresentMode::Fifo),
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: vec![],
        };

        Ok((surface_config, transparent_alpha_mode, opaque_alpha_mode))
    }

    fn new_internal(
        gpu_context: Option<GpuContext>,
        context: &WgpuContext,
        surface: wgpu::Surface<'static>,
        config: WgpuSurfaceConfig,
        surface_configured: bool,
        compositor_gpu: Option<CompositorGpuHint>,
        atlas: Arc<WgpuAtlas>,
    ) -> anyhow::Result<Self> {
        let (surface_config, transparent_alpha_mode, opaque_alpha_mode) =
            Self::surface_configuration(&surface, &context.adapter, &context.device, &config)?;
        // Adapter selection configures the surface with this same configuration when it
        // creates the context, so only configure it here when that did not happen.
        if !surface_configured {
            surface.configure(&context.device, &surface_config);
        }

        let surface_format = surface_config.format;
        let alpha_mode = surface_config.alpha_mode;
        let max_texture_size = context.device.limits().max_texture_dimension_2d;
        let core = WgpuRendererCore::new(context, atlas.clone(), surface_format, alpha_mode);

        Ok(Self {
            context: gpu_context,
            compositor_gpu,
            state: RendererState::Ready { surface, core },
            surface_config,
            atlas,
            transparent_alpha_mode,
            opaque_alpha_mode,
            max_texture_size,
            is_bgr: false,
            failed_frame_count: 0,
            device_errors: Arc::clone(context.errors()),
            observed_error_generation: 0,
            last_surface_error: None,
            needs_redraw: false,
        })
    }
}

impl WgpuRendererCore {
    fn create_bind_group_layouts(
        device: &wgpu::Device,
        uses_texture_instance_data: bool,
    ) -> WgpuBindGroupLayouts {
        let globals =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("globals_layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<GlobalParams>() as u64
                            ),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<GammaParams>() as u64
                            ),
                        },
                        count: None,
                    },
                ],
            });

        let instance_data_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: if uses_texture_instance_data {
                wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                }
            } else {
                wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                }
            },
            count: None,
        };

        let instances = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("instances_layout"),
            entries: &[instance_data_entry],
        });

        // Path tiles read their curves and paints too. The texture transport
        // reads all three from the one instance texture.
        let path_tiles = if uses_texture_instance_data {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("path_tiles_layout"),
                entries: &[instance_data_entry],
            })
        } else {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("path_tiles_layout"),
                entries: &[
                    instance_data_entry,
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        ..instance_data_entry
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        ..instance_data_entry
                    },
                ],
            })
        };

        let texture = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let surfaces = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("surfaces_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(
                            std::mem::size_of::<SurfaceParams>() as u64
                        ),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let layer =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("layer_layout"),
                entries: &[
                    wgpu::BindGroupLayoutEntry {
                        binding: 0,
                        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                        ty: wgpu::BindingType::Buffer {
                            ty: wgpu::BufferBindingType::Uniform,
                            has_dynamic_offset: false,
                            min_binding_size: NonZeroU64::new(
                                std::mem::size_of::<LayerParams>() as u64
                            ),
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 1,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 2,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Texture {
                            sample_type: wgpu::TextureSampleType::Float { filterable: true },
                            view_dimension: wgpu::TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    wgpu::BindGroupLayoutEntry {
                        binding: 3,
                        visibility: wgpu::ShaderStages::FRAGMENT,
                        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                        count: None,
                    },
                ],
            });

        WgpuBindGroupLayouts {
            globals,
            instances,
            path_tiles,
            texture,
            surfaces,
            layer,
        }
    }

    fn create_instance_texture(
        device: &wgpu::Device,
        requested_capacity: u64,
        max_texture_dimension: u32,
    ) -> (InstanceData, u64) {
        let texel_count = requested_capacity.div_ceil(INSTANCE_TEXTURE_TEXEL_SIZE);
        let width = texel_count.min(u64::from(max_texture_dimension)).max(1) as u32;
        let height = texel_count
            .div_ceil(u64::from(width))
            .min(u64::from(max_texture_dimension))
            .max(1) as u32;
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("instance_texture"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let capacity = u64::from(width) * u64::from(height) * INSTANCE_TEXTURE_TEXEL_SIZE;
        (
            InstanceData::Texture {
                texture,
                view,
                width,
                height,
            },
            capacity,
        )
    }

    fn create_pipelines(
        device: &wgpu::Device,
        layouts: &WgpuBindGroupLayouts,
        surface_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
        dual_source_blending: bool,
        uses_texture_instance_data: bool,
    ) -> WgpuPipelines {
        // Diagnostic guard: verify the device actually has
        // DUAL_SOURCE_BLENDING. We have a crash report (ZED-5G1) where a
        // feature mismatch caused a wgpu-hal abort, but we haven't
        // identified the code path that produces the mismatch. This
        // guard prevents the crash and logs more evidence.
        // Remove this check once:
        // a) We find and fix the root cause, or
        // b) There are no reports of this warning appearing for some time.
        let device_has_feature = device
            .features()
            .contains(wgpu::Features::DUAL_SOURCE_BLENDING);
        if dual_source_blending && !device_has_feature {
            log::error!(
                "BUG: dual_source_blending flag is true but device does not \
                 have DUAL_SOURCE_BLENDING enabled (device features: {:?}). \
                 Falling back to mono text rendering. Please report this at \
                 https://github.com/zed-industries/zed/issues",
                device.features(),
            );
        }
        let dual_source_blending = dual_source_blending && device_has_feature;

        // Astryx patch R50: the constant lets a WebGPU-only browser build drop these sources.
        let (shader_source, subpixel_shader_source) =
            if crate::WEBGL2_IN_THIS_BUILD && uses_texture_instance_data {
                (WEBGL_SHADERS, SUBPIXEL_WEBGL_SHADERS)
            } else {
                (STORAGE_BUFFER_SHADERS, SUBPIXEL_STORAGE_BUFFER_SHADERS)
            };
        let shader_module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gpui_shaders"),
            source: wgpu::ShaderSource::Wgsl(shader_source.into()),
        });

        let subpixel_shader_module = if dual_source_blending {
            Some(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("gpui_subpixel_shaders"),
                source: wgpu::ShaderSource::Wgsl(subpixel_shader_source.into()),
            }))
        } else {
            None
        };

        let premultiplied_alpha = alpha_mode == wgpu::CompositeAlphaMode::PreMultiplied;
        let blend_mode = if premultiplied_alpha {
            wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING
        } else {
            wgpu::BlendState::ALPHA_BLENDING
        };

        let color_target = wgpu::ColorTargetState {
            format: surface_format,
            blend: Some(blend_mode),
            write_mask: wgpu::ColorWrites::ALL,
        };

        let create_pipeline = |name: &str,
                               vs_entry: &str,
                               fs_entry: &str,
                               globals_layout: &wgpu::BindGroupLayout,
                               data_layout: &wgpu::BindGroupLayout,
                               texture_layout: Option<&wgpu::BindGroupLayout>,
                               topology: wgpu::PrimitiveTopology,
                               color_targets: &[Option<wgpu::ColorTargetState>],
                               depth_write_enabled: bool,
                               module: &wgpu::ShaderModule| {
            let mut bind_group_layouts = vec![Some(globals_layout), Some(data_layout)];
            bind_group_layouts.extend(texture_layout.map(Some));
            let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(&format!("{name}_layout")),
                bind_group_layouts: &bind_group_layouts,
                immediate_size: 0,
            });

            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&pipeline_layout),
                vertex: wgpu::VertexState {
                    module,
                    entry_point: Some(vs_entry),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module,
                    entry_point: Some(fs_entry),
                    targets: color_targets,
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    unclipped_depth: false,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: Some(depth_write_enabled),
                    depth_compare: Some(wgpu::CompareFunction::Greater),
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        let quads = create_pipeline(
            "quads",
            "vs_quad",
            "fs_quad",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            false,
            &shader_module,
        );

        let opaque_quads = create_pipeline(
            "opaque_quads",
            "vs_opaque_quad",
            "fs_opaque_quad",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::ColorTargetState {
                format: surface_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
            true,
            &shader_module,
        );

        let shadows = create_pipeline(
            "shadows",
            "vs_shadow",
            "fs_shadow",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            false,
            &shader_module,
        );

        let path_tiles = create_pipeline(
            "path_tiles",
            "vs_path_tile",
            "fs_path_tile",
            &layouts.globals,
            &layouts.path_tiles,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            false,
            &shader_module,
        );

        let underlines = create_pipeline(
            "underlines",
            "vs_underline",
            "fs_underline",
            &layouts.globals,
            &layouts.instances,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            false,
            &shader_module,
        );

        let mono_sprites = create_pipeline(
            "mono_sprites",
            "vs_mono_sprite",
            "fs_mono_sprite",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            false,
            &shader_module,
        );

        let subpixel_sprites = if let Some(subpixel_module) = &subpixel_shader_module {
            let subpixel_blend = wgpu::BlendState {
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

            Some(create_pipeline(
                "subpixel_sprites",
                "vs_mono_sprite",
                "fs_subpixel_sprite",
                &layouts.globals,
                &layouts.instances,
                Some(&layouts.texture),
                wgpu::PrimitiveTopology::TriangleStrip,
                &[Some(wgpu::ColorTargetState {
                    format: surface_format,
                    blend: Some(subpixel_blend),
                    write_mask: wgpu::ColorWrites::COLOR,
                })],
                false,
                subpixel_module,
            ))
        } else {
            None
        };

        let poly_sprites = create_pipeline(
            "poly_sprites",
            "vs_poly_sprite",
            "fs_poly_sprite",
            &layouts.globals,
            &layouts.instances,
            Some(&layouts.texture),
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target.clone())],
            false,
            &shader_module,
        );

        let surfaces = create_pipeline(
            "surfaces",
            "vs_surface",
            "fs_surface",
            &layouts.globals,
            &layouts.surfaces,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(color_target)],
            false,
            &shader_module,
        );

        // Offscreen layers (Astryx patch R3): their textures hold
        // premultiplied colors whatever the target's alpha mode.
        let layer_composite = create_pipeline(
            "layer_composite",
            "vs_layer_composite",
            "fs_layer_composite",
            &layouts.globals,
            &layouts.layer,
            None,
            wgpu::PrimitiveTopology::TriangleStrip,
            &[Some(wgpu::ColorTargetState {
                format: surface_format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            false,
            &shader_module,
        );
        let layer_blur = {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("layer_blur_layout"),
                bind_group_layouts: &[Some(&layouts.globals), Some(&layouts.layer)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("layer_blur"),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &shader_module,
                    entry_point: Some("vs_layer_blur"),
                    buffers: &[],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader_module,
                    entry_point: Some("fs_layer_blur"),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: surface_format,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        WgpuPipelines {
            quads,
            opaque_quads,
            shadows,
            path_tiles,
            underlines,
            mono_sprites,
            subpixel_sprites,
            poly_sprites,
            surfaces,
            layer_composite,
            layer_blur,
            premultiplied_alpha,
        }
    }
}

impl WgpuRenderer {
    /// Records the new drawable size and reconfigures the surface when one is present.
    /// The size is kept even without GPU resources so that recovery restores it.
    pub fn update_drawable_size(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;

        if width == self.surface_config.width && height == self.surface_config.height {
            return;
        }

        let clamped_width = width.min(self.max_texture_size);
        let clamped_height = height.min(self.max_texture_size);
        if clamped_width != width || clamped_height != height {
            warn!(
                "Requested surface size ({}, {}) exceeds maximum texture dimension {}. \
                 Clamping to ({}, {}). Window content may not fill the entire window.",
                width, height, self.max_texture_size, clamped_width, clamped_height
            );
        }
        self.surface_config.width = clamped_width.max(1);
        self.surface_config.height = clamped_height.max(1);

        if let RendererState::Ready { surface, core } = &self.state {
            surface.configure(&core.resources.device, &self.surface_config);
        }
    }

    pub fn set_subpixel_layout(&mut self, is_bgr: bool) {
        self.is_bgr = is_bgr;
        if let Some(core) = self.core_mut() {
            core.is_bgr = is_bgr;
        }
    }

    pub fn update_transparency(&mut self, transparent: bool) {
        let new_alpha_mode = if transparent {
            self.transparent_alpha_mode
        } else {
            self.opaque_alpha_mode
        };
        if new_alpha_mode == self.surface_config.alpha_mode {
            return;
        }
        self.surface_config.alpha_mode = new_alpha_mode;
        let format = self.surface_config.format;

        let Some(core) = self.core_mut() else {
            return;
        };
        core.rebuild_pipelines(format, new_alpha_mode);

        if let RendererState::Ready { surface, core } = &self.state {
            surface.configure(&core.resources.device, &self.surface_config);
        }
    }

    #[allow(dead_code)]
    pub fn viewport_size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.surface_config.width as i32),
            height: DevicePixels(self.surface_config.height as i32),
        }
    }

    pub fn sprite_atlas(&self) -> &Arc<WgpuAtlas> {
        &self.atlas
    }

    pub fn supports_dual_source_blending(&self) -> bool {
        self.core().is_some_and(|core| core.dual_source_blending)
    }

    /// Returns `None` once GPU resources have been released by `destroy` or a pending
    /// device recovery.
    pub fn gpu_specs(&self) -> Option<GpuSpecs> {
        let adapter_info = &self.core()?.adapter_info;
        Some(GpuSpecs {
            is_software_emulated: adapter_info.device_type == wgpu::DeviceType::Cpu,
            device_name: adapter_info.name.clone(),
            driver_name: adapter_info.driver.clone(),
            driver_info: adapter_info.driver_info.clone(),
        })
    }

    pub fn max_texture_size(&self) -> u32 {
        self.max_texture_size
    }

    pub fn draw(&mut self, scene: &Scene) -> bool {
        #[cfg(target_family = "wasm")]
        if self.device_lost() {
            if matches!(self.state, RendererState::Ready { .. }) {
                // Astryx patch R72: gpui_web tells the page (its graphics-lost event), which
                // reloads, or says on the page that drawing stopped when nothing takes over.
                log::warn!("Browser graphics context was lost; rendering has stopped.");
                self.unconfigure_surface();
            }
            return false;
        }

        // Bail out early if the surface has been unconfigured (e.g. during
        // Android background/rotation transitions).  Attempting to acquire
        // a texture from an unconfigured surface can block indefinitely on
        // some drivers (Adreno).
        let RendererState::Ready { surface, core } = &mut self.state else {
            return false;
        };

        if let Some(error) = self.last_surface_error.take().or_else(|| {
            self.device_errors
                .observe_error(&mut self.observed_error_generation)
        }) {
            self.failed_frame_count += 1;
            log::error!(
                "GPU error during frame (failure {} of 10): {error}",
                self.failed_frame_count
            );

            // TBD. Does retrying more actually help?
            if self.failed_frame_count > 10 {
                panic!("Too many consecutive GPU errors. Last error: {error}");
            } else if self.failed_frame_count > 5 {
                self.atlas.clear();
                self.needs_redraw = true;
                self.failed_frame_count = 0;
                return false;
            }
        } else {
            self.failed_frame_count = 0;
        }

        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                // Textures must be destroyed before the surface can be reconfigured.
                drop(frame);
                surface.configure(&core.resources.device, &self.surface_config);
                return false;
            }
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                surface.configure(&core.resources.device, &self.surface_config);
                return false;
            }
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                return false;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                self.last_surface_error = Some("Surface texture validation error".to_string());
                return false;
            }
        };

        // The acquired texture is the authority on frame dimensions; the surface
        // configuration is only a request.
        let size = Size {
            width: DevicePixels(frame.texture.width() as i32),
            height: DevicePixels(frame.texture.height() as i32),
        };
        let frame_view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        if let Err(error) = core.render_frame(scene, &frame_view, size, wgpu::Color::TRANSPARENT) {
            log::error!("{error:#}");
            return false;
        }

        core.resources.queue.present(frame);
        #[cfg(not(target_family = "wasm"))]
        if core.atlas.take_dropped_textures() {
            core.atlas.schedule_reclaim_poll();
        }
        true
    }
}

impl WgpuRendererCore {
    fn new(
        context: &WgpuContext,
        atlas: Arc<WgpuAtlas>,
        target_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) -> Self {
        let device = Arc::clone(&context.device);
        let queue = Arc::clone(&context.queue);
        let rendering_params = RenderingParameters::new();
        let uses_texture_instance_data = context.uses_texture_instance_data();
        let dual_source_blending = context.supports_dual_source_blending();
        let bind_group_layouts =
            Self::create_bind_group_layouts(&device, uses_texture_instance_data);
        let pipelines = Self::create_pipelines(
            &device,
            &bind_group_layouts,
            target_format,
            alpha_mode,
            dual_source_blending,
            uses_texture_instance_data,
        );
        let atlas_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("atlas_sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uniform_alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
        let globals_size = std::mem::size_of::<GlobalParams>() as u64;
        let gamma_size = std::mem::size_of::<GammaParams>() as u64;
        let gamma_offset = globals_size.next_multiple_of(uniform_alignment);
        let globals_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals_buffer"),
            size: gamma_offset + gamma_size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let (
            instance_data,
            instance_data_capacity,
            max_instance_data_size,
            instance_data_alignment,
        ) = if uses_texture_instance_data {
            let max_texture_dimension = device.limits().max_texture_dimension_2d;
            let max_instance_data_size = (u64::from(max_texture_dimension).pow(2)
                * INSTANCE_TEXTURE_TEXEL_SIZE)
                .min(MAX_INSTANCE_BUFFER_SIZE);
            let initial_capacity = (2 * 1024 * 1024).min(max_instance_data_size);
            let (instance_data, capacity) =
                Self::create_instance_texture(&device, initial_capacity, max_texture_dimension);
            (
                instance_data,
                capacity,
                max_instance_data_size,
                INSTANCE_TEXTURE_TEXEL_SIZE,
            )
        } else {
            let max_buffer_size = device
                .limits()
                .max_buffer_size
                .min(device.limits().max_storage_buffer_binding_size)
                .min(MAX_INSTANCE_BUFFER_SIZE);
            let initial_capacity = (2 * 1024 * 1024).min(max_buffer_size);
            let buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("instance_buffer"),
                size: initial_capacity,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            (
                InstanceData::Storage(buffer),
                initial_capacity,
                max_buffer_size,
                device.limits().min_storage_buffer_offset_alignment as u64,
            )
        };
        let globals_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals_bind_group"),
            layout: &bind_group_layouts.globals,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: 0,
                        size: NonZeroU64::new(globals_size),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &globals_buffer,
                        offset: gamma_offset,
                        size: NonZeroU64::new(gamma_size),
                    }),
                },
            ],
        });
        let max_texture_size = device.limits().max_texture_dimension_2d;
        let layer_mask_placeholder = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("layer_mask_placeholder"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default());

        Self {
            resources: WgpuResources {
                device,
                queue,
                pipelines,
                bind_group_layouts,
                atlas_sampler,
                atlas_texture_bind_groups: FxHashMap::default(),
                globals_buffer,
                globals_bind_group,
                instance_data,
                layer_mask_placeholder,
            },
            atlas,
            gamma_offset,
            instance_data_capacity,
            max_instance_data_size,
            instance_data_alignment,
            uses_texture_instance_data,
            rendering_params,
            is_bgr: false,
            dual_source_blending,
            transient_attachments: context.supports_transient_attachments(),
            adapter_info: context.adapter.get_info(),
            depth_texture: None,
            layer_pool: LayerTexturePool::default(),
            layer_format: target_format,
            #[cfg(all(
                not(target_family = "wasm"),
                any(test, feature = "bench-support", feature = "test-support")
            ))]
            target_format,
            max_texture_size,
        }
    }

    fn resources(&self) -> &WgpuResources {
        &self.resources
    }

    fn rebuild_pipelines(
        &mut self,
        surface_format: wgpu::TextureFormat,
        alpha_mode: wgpu::CompositeAlphaMode,
    ) {
        if surface_format != self.layer_format {
            self.layer_format = surface_format;
            self.layer_pool.clear();
        }
        self.resources.pipelines = Self::create_pipelines(
            &self.resources.device,
            &self.resources.bind_group_layouts,
            surface_format,
            alpha_mode,
            self.dual_source_blending,
            self.uses_texture_instance_data,
        );
    }

    fn resources_mut(&mut self) -> &mut WgpuResources {
        &mut self.resources
    }

    fn render_frame(
        &mut self,
        scene: &Scene,
        target_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        clear_color: wgpu::Color,
    ) -> Result<wgpu::SubmissionIndex> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid render target size: {size:?}"
        );
        anyhow::ensure!(
            size.width.0 as u32 <= self.max_texture_size
                && size.height.0 as u32 <= self.max_texture_size,
            "render target size {size:?} exceeds maximum texture dimension {}",
            self.max_texture_size
        );

        self.atlas.before_frame();

        let gamma_params = GammaParams {
            gamma_ratios: self.rendering_params.gamma_ratios,
            grayscale_enhanced_contrast: self.rendering_params.grayscale_enhanced_contrast,
            subpixel_enhanced_contrast: self.rendering_params.subpixel_enhanced_contrast,
            is_bgr: self.is_bgr as u32,
            _pad: 0,
        };
        self.resources.queue.write_buffer(
            &self.resources.globals_buffer,
            self.gamma_offset,
            bytemuck::bytes_of(&gamma_params),
        );

        self.layer_pool.begin_frame();
        self.prepare_texture_bind_groups(scene);
        let result = self.render_frame_with_layers(scene, target_view, size, clear_color);
        self.layer_pool.end_frame();
        result.inspect_err(|_| {
            // Queue writes are staged before encoding; flush them even if the frame fails.
            self.resources.queue.submit(std::iter::empty());
        })
    }

    /// Draws the scene's offscreen layers into pooled textures, each
    /// submitted on its own, then the scene, compositing them.
    fn render_frame_with_layers(
        &mut self,
        scene: &Scene,
        target_view: &wgpu::TextureView,
        size: Size<DevicePixels>,
        clear_color: wgpu::Color,
    ) -> Result<wgpu::SubmissionIndex> {
        let layers = self.render_layers(scene)?;
        self.ensure_depth_texture(size);
        let depth_view = self
            .depth_texture
            .as_ref()
            .context("depth texture missing")?
            .view
            .clone();
        let target = PassTarget {
            view: target_view,
            depth_view: &depth_view,
            size,
            origin: [0.0, 0.0],
            sampled_size: None,
        };
        let result = if scene.backdrop_blurs.is_empty() {
            self.record_frame(scene, &target, clear_color, &layers)
        } else {
            self.record_frame_aside(scene, &target, clear_color, &layers)
        };
        self.release_layers(layers);
        result
    }

    /// Draws a frame with backdrop blurs (Astryx patch R2). They read the target,
    /// which a surface's texture can't be (it is only a render attachment, and
    /// WebGL2 can't read the canvas at all), so the frame is drawn into a texture
    /// of its own, then drawn onto `target`.
    fn record_frame_aside(
        &mut self,
        scene: &Scene,
        target: &PassTarget<'_>,
        clear_color: wgpu::Color,
        layers: &[Option<RenderedLayer>],
    ) -> Result<wgpu::SubmissionIndex> {
        let width = target.size.width.0 as u32;
        let height = target.size.height.0 as u32;
        let frame_texture = self.layer_pool.acquire(
            &self.resources.device,
            self.layer_format,
            width,
            height,
            self.max_texture_size,
        );
        let aside = PassTarget {
            view: &frame_texture.view,
            depth_view: &frame_texture.depth_view,
            size: target.size,
            origin: [0.0, 0.0],
            sampled_size: Some([frame_texture.width as f32, frame_texture.height as f32]),
        };
        let result = self
            .record_frame(scene, &aside, clear_color, layers)
            .map(|_| {
                let whole = [0.0, 0.0, width as f32, height as f32];
                let params = LayerParams {
                    region: whole,
                    texture_size: [frame_texture.width as f32, frame_texture.height as f32],
                    clip: whole,
                    ..LayerParams::default()
                };
                let bind_group = self.layer_bind_group(&params, &frame_texture.view, None);
                let resources = self.resources();
                let mut encoder =
                    resources
                        .device
                        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                            label: Some("frame_aside_encoder"),
                        });
                {
                    let mut pass = begin_scene_pass(
                        &mut encoder,
                        target,
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        &resources.globals_bind_group,
                    );
                    // In front of the cleared depth, which the composite tests against.
                    pass.set_viewport(0.0, 0.0, width as f32, height as f32, 1.0, 1.0);
                    pass.set_pipeline(&resources.pipelines.layer_composite);
                    pass.set_bind_group(1, &bind_group, &[]);
                    pass.draw(0..4, 0..1);
                }
                resources.queue.submit(std::iter::once(encoder.finish()))
            });
        self.layer_pool.release(frame_texture);
        result
    }

    /// Draws each offscreen layer of `scene` (and the layers inside them)
    /// into a pooled texture, blurred when its filter says so.
    fn render_layers(&mut self, scene: &Scene) -> Result<Vec<Option<RenderedLayer>>> {
        let mut rendered = Vec::with_capacity(scene.offscreen_layers.len());
        for layer in &scene.offscreen_layers {
            match self.render_layer(layer) {
                Ok(layer) => rendered.push(layer),
                Err(error) => {
                    self.release_layers(rendered);
                    return Err(error);
                }
            }
        }
        Ok(rendered)
    }

    fn render_layer(&mut self, layer: &OffscreenLayer) -> Result<Option<RenderedLayer>> {
        let width = layer.region.size.width.0;
        let height = layer.region.size.height.0;
        if width <= 0
            || height <= 0
            || width as u32 > self.max_texture_size
            || height as u32 > self.max_texture_size
        {
            return Ok(None);
        }
        let (width, height) = (width as u32, height as u32);
        let color = self.draw_layer_scene(&layer.content, layer, width, height)?;
        let mask = match &layer.mask {
            Some(mask) => match self.draw_layer_scene(mask, layer, width, height) {
                Ok(mask) => Some(mask),
                Err(error) => {
                    self.layer_pool.release(color);
                    return Err(error);
                }
            },
            None => None,
        };
        let rendered = RenderedLayer { color, mask };
        if layer.filter.blur > 0.0
            && let Err(error) = self.blur_layer(&rendered.color, layer, width, height)
        {
            self.release_layers(vec![Some(rendered)]);
            return Err(error);
        }
        Ok(Some(rendered))
    }

    /// Draws `scene`, a layer's content or mask, into a pooled texture
    /// covering the layer's region.
    fn draw_layer_scene(
        &mut self,
        scene: &Scene,
        layer: &OffscreenLayer,
        width: u32,
        height: u32,
    ) -> Result<LayerTexture> {
        let children = self.render_layers(scene)?;
        let texture = self.layer_pool.acquire(
            &self.resources.device,
            self.layer_format,
            width,
            height,
            self.max_texture_size,
        );
        let target = PassTarget {
            view: &texture.view,
            depth_view: &texture.depth_view,
            size: Size {
                width: DevicePixels(width as i32),
                height: DevicePixels(height as i32),
            },
            origin: [
                layer.region.origin.x.0 as f32,
                layer.region.origin.y.0 as f32,
            ],
            sampled_size: Some([texture.width as f32, texture.height as f32]),
        };
        let result = self.record_frame(scene, &target, wgpu::Color::TRANSPARENT, &children);
        self.release_layers(children);
        match result {
            Ok(_) => Ok(texture),
            Err(error) => {
                self.layer_pool.release(texture);
                Err(error)
            }
        }
    }

    /// Blurs a layer's texture in place: horizontally into a scratch
    /// texture, then vertically back.
    fn blur_layer(
        &mut self,
        texture: &LayerTexture,
        layer: &OffscreenLayer,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let scratch = self.layer_pool.acquire(
            &self.resources.device,
            self.layer_format,
            width,
            height,
            self.max_texture_size,
        );
        let blur_params = |source: &LayerTexture, direction: [f32; 2]| LayerParams {
            region: [0.0, 0.0, width as f32, height as f32],
            texture_size: [source.width as f32, source.height as f32],
            blur_direction: direction,
            blur_sigma: layer.filter.blur,
            ..LayerParams::default()
        };
        let horizontal =
            self.layer_bind_group(&blur_params(texture, [1.0, 0.0]), &texture.view, None);
        let vertical =
            self.layer_bind_group(&blur_params(&scratch, [0.0, 1.0]), &scratch.view, None);
        let mut encoder =
            self.resources
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("layer_blur_encoder"),
                });
        self.encode_blur_passes(
            &mut encoder,
            [(&scratch, &horizontal), (texture, &vertical)],
            width,
            height,
        );
        self.resources
            .queue
            .submit(std::iter::once(encoder.finish()));
        self.layer_pool.release(scratch);
        Ok(())
    }

    /// Encodes a blur's two passes, each drawing its bind group's source into a
    /// destination's top-left `width` by `height` pixels.
    fn encode_blur_passes(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        passes: [(&LayerTexture, &wgpu::BindGroup); 2],
        width: u32,
        height: u32,
    ) {
        for (destination, bind_group) in passes {
            self.encode_blur_pass(encoder, destination, bind_group, width, height);
        }
    }

    /// Encodes one blur pass, drawing its bind group's source into a destination's
    /// top-left `width` by `height` pixels.
    fn encode_blur_pass(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        destination: &LayerTexture,
        bind_group: &wgpu::BindGroup,
        width: u32,
        height: u32,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("layer_blur_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &destination.view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, width as f32, height as f32, 0.0, 1.0);
        pass.set_pipeline(&self.resources.pipelines.layer_blur);
        pass.set_bind_group(0, &self.resources.globals_bind_group, &[]);
        pass.set_bind_group(1, bind_group, &[]);
        pass.draw(0..4, 0..1);
    }

    /// Filters what `target` holds behind a backdrop blur (Astryx patches R2, R35) into a
    /// pooled texture, encoded into `encoder` after what is drawn so far, as
    /// [`BackdropBlurPlan`] says: a small blur horizontally from the target's `region` into
    /// a scratch texture, then vertically into the result; a large one halves the region
    /// first (the first halving adding the mirrored border) and blurs the reduced copy; no
    /// blur copies the region. Every pass mirrors the pixels beyond its source's edges.
    /// Returns the result with the bind group that draws it back over the blur's rounded
    /// rectangle, recolored.
    fn encode_backdrop_blur(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        blur: &BackdropBlur,
        region: [u32; 4],
        target: &PassTarget<'_>,
        target_size: [f32; 2],
    ) -> (LayerTexture, wgpu::BindGroup) {
        let [x, y, width, height] = region;
        let plan = BackdropBlurPlan::new(blur.sigma);
        let (format, max_size) = (self.layer_format, self.max_texture_size);
        // A pass reading `size` pixels of `source` (the target's region while it is
        // `None`), `scale` of them to a destination pixel.
        let pass = |source: Option<&LayerTexture>,
                    size: [u32; 2],
                    direction: [f32; 2],
                    sigma: f32,
                    scale: f32,
                    padding: f32| LayerParams {
            region: match source {
                None => [x as f32, y as f32, size[0] as f32, size[1] as f32],
                Some(_) => [0.0, 0.0, size[0] as f32, size[1] as f32],
            },
            texture_size: source.map_or(target_size, |source| {
                [source.width as f32, source.height as f32]
            }),
            blur_direction: direction,
            blur_sigma: sigma,
            blur_mirror: 1.0,
            blur_scale: scale,
            padding: [padding; 2],
            ..LayerParams::default()
        };
        let mut current: Option<LayerTexture> = None;
        let mut size = [width, height];
        for level in 1..=plan.halvings {
            let next_size = [
                plan.halved_size(width, level),
                plan.halved_size(height, level),
            ];
            let next = self.layer_pool.acquire(
                &self.resources.device,
                format,
                next_size[0],
                next_size[1],
                max_size,
            );
            let padding = if level == 1 { plan.padding as f32 } else { 0.0 };
            let params = pass(current.as_ref(), size, [0.0; 2], 0.0, 2.0, padding);
            let source = current
                .as_ref()
                .map_or(target.view, |current| &current.view);
            let bind_group = self.layer_bind_group(&params, source, None);
            self.encode_blur_pass(encoder, &next, &bind_group, next_size[0], next_size[1]);
            // The encoder runs its passes in order, so the texture can be reused after.
            if let Some(previous) = current.replace(next) {
                self.layer_pool.release(previous);
            }
            size = next_size;
        }
        let blurred =
            self.layer_pool
                .acquire(&self.resources.device, format, size[0], size[1], max_size);
        if blur.sigma > 0.0 {
            let scratch =
                self.layer_pool
                    .acquire(&self.resources.device, format, size[0], size[1], max_size);
            let source = current
                .as_ref()
                .map_or(target.view, |current| &current.view);
            let horizontal = self.layer_bind_group(
                &pass(current.as_ref(), size, [1.0, 0.0], plan.sigma, 1.0, 0.0),
                source,
                None,
            );
            let vertical = self.layer_bind_group(
                &pass(Some(&scratch), size, [0.0, 1.0], plan.sigma, 1.0, 0.0),
                &scratch.view,
                None,
            );
            self.encode_blur_passes(
                encoder,
                [(&scratch, &horizontal), (&blurred, &vertical)],
                size[0],
                size[1],
            );
            self.layer_pool.release(scratch);
        } else {
            let copy = self.layer_bind_group(
                &pass(None, size, [0.0; 2], 0.0, 1.0, 0.0),
                target.view,
                None,
            );
            self.encode_blur_pass(encoder, &blurred, &copy, size[0], size[1]);
        }
        if let Some(current) = current {
            self.layer_pool.release(current);
        }
        let params = LayerParams::for_backdrop(
            blur,
            [
                x as f32 + target.origin[0],
                y as f32 + target.origin[1],
                width as f32,
                height as f32,
            ],
            &blurred,
            plan,
        );
        let bind_group = self.layer_bind_group(&params, &blurred.view, None);
        (blurred, bind_group)
    }

    /// A bind group for one layer draw: its parameters, its texture and its
    /// painted mask.
    fn layer_bind_group(
        &self,
        params: &LayerParams,
        texture: &wgpu::TextureView,
        mask: Option<&wgpu::TextureView>,
    ) -> wgpu::BindGroup {
        let resources = &self.resources;
        let buffer = resources.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("layer_params"),
            size: std::mem::size_of::<LayerParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        resources
            .queue
            .write_buffer(&buffer, 0, bytemuck::bytes_of(params));
        resources
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("layer_bind_group"),
                layout: &resources.bind_group_layouts.layer,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(texture),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(
                            mask.unwrap_or(&resources.layer_mask_placeholder),
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&resources.atlas_sampler),
                    },
                ],
            })
    }

    fn release_layers(&mut self, layers: Vec<Option<RenderedLayer>>) {
        for layer in layers.into_iter().flatten() {
            self.layer_pool.release(layer.color);
            if let Some(mask) = layer.mask {
                self.layer_pool.release(mask);
            }
        }
    }

    /// Draws `scene` into `target` and submits it, compositing its offscreen
    /// layers from `layers` (indexed like `scene.offscreen_layers`).
    fn record_frame(
        &mut self,
        scene: &Scene,
        target: &PassTarget<'_>,
        clear_color: wgpu::Color,
        layers: &[Option<RenderedLayer>],
    ) -> Result<wgpu::SubmissionIndex> {
        let size = target.size;
        let mut instance_offset = 0;
        let instance_bindings = self
            .write_instances(scene, &mut instance_offset)
            .with_context(|| {
                format!(
                    "scene too large: {} paths, {} shadows, {} quads, {} underlines, {} monochrome sprites, {} subpixel sprites, {} polychrome sprites",
                    scene.paths.len(),
                    scene.shadows.len(),
                    scene.quads.len(),
                    scene.underlines.len(),
                    scene.monochrome_sprites.len(),
                    scene.subpixel_sprites.len(),
                    scene.polychrome_sprites.len(),
                )
            })?;
        let depth_scale = quad_depth_scale(scene.quads.len());
        // A backdrop blur reads what is drawn before it, so in a pass with one,
        // opaque rectangles are drawn in order rather than ahead of everything
        // (Astryx patch R2).
        let opaque_prepass = scene.backdrop_blurs.is_empty();
        let globals = GlobalParams {
            viewport_size: [size.width.0 as f32, size.height.0 as f32],
            path_paint_base: instance_bindings.path_tiles.paint_base,
            path_curve_base: instance_bindings.path_tiles.curve_base,
            depth_scale,
            quad_count: scene.quads.len() as u32,
            premultiplied_alpha: self.resources().pipelines.premultiplied_alpha as u32,
            opaque_prepass: opaque_prepass as u32,
            origin: target.origin,
            pad2: [0; 2],
        };
        self.resources().queue.write_buffer(
            &self.resources().globals_buffer,
            0,
            bytemuck::bytes_of(&globals),
        );
        // Each composite's parameters and textures, made before the pass.
        let composite_bind_groups = scene
            .layer_composites
            .iter()
            .map(|composite| {
                let index = composite.layer as usize;
                let (Some(layer), Some(Some(rendered))) =
                    (scene.offscreen_layers.get(index), layers.get(index))
                else {
                    return None;
                };
                let params = LayerParams::for_composite(
                    composite,
                    layer,
                    &rendered.color,
                    rendered.mask.as_ref(),
                );
                Some(self.layer_bind_group(
                    &params,
                    &rendered.color.view,
                    rendered.mask.as_ref().map(|mask| &mask.view),
                ))
            })
            .collect::<Vec<_>>();
        // Quads are written first, so their instance indices are their
        // indices in `scene.quads` on both transports, which the quad depths
        // rely on.
        debug_assert_eq!(instance_bindings.quads.first_instance, 0);

        let mut encoder =
            self.resources()
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("main_encoder"),
                });

        {
            let mut pass = begin_scene_pass(
                &mut encoder,
                target,
                wgpu::LoadOp::Clear(clear_color),
                &self.resources().globals_bind_group,
            );

            if opaque_prepass {
                self.draw_instances(
                    &instance_bindings.quads,
                    &self.resources().pipelines.opaque_quads,
                    instance_range(0..scene.quads.len()),
                    &mut pass,
                );
            }

            let viewport_width = size.width.0 as f32;
            let viewport_height = size.height.0 as f32;
            let mut quad_cursor: u32 = 0;
            let mut path_tile_cursor = 0;
            for batch in scene.batches_with_layers() {
                // Quad shaders assign each quad its own depth.
                // In every other batch type, the depth is fixed to the position of the quad cursor.
                let (minimum_depth, maximum_depth) =
                    if matches!(&batch, SceneBatch::Primitives(PrimitiveBatch::Quads(_))) {
                        (0.0, 1.0)
                    } else {
                        let depth = quad_depth(quad_cursor, depth_scale);
                        (depth, depth)
                    };
                pass.set_viewport(
                    0.0,
                    0.0,
                    viewport_width,
                    viewport_height,
                    minimum_depth,
                    maximum_depth,
                );

                let batch = match batch {
                    SceneBatch::Primitives(batch) => batch,
                    SceneBatch::Layers(range) => {
                        for bind_group in composite_bind_groups[range].iter().flatten() {
                            pass.set_pipeline(&self.resources().pipelines.layer_composite);
                            pass.set_bind_group(1, bind_group, &[]);
                            pass.draw(0..4, 0..1);
                        }
                        continue;
                    }
                    // Astryx patch R2: the pass ends so the blur can read what it
                    // drew, and the next one loads it. Frames with blurs are drawn
                    // into a texture that can be read (`record_frame_aside`).
                    SceneBatch::BackdropBlurs(range) => {
                        for blur in &scene.backdrop_blurs[range] {
                            let (Some(target_size), Some(region)) =
                                (target.sampled_size, backdrop_region(blur, target))
                            else {
                                continue;
                            };
                            drop(pass);
                            let (blurred, bind_group) = self.encode_backdrop_blur(
                                &mut encoder,
                                blur,
                                region,
                                target,
                                target_size,
                            );
                            pass = begin_scene_pass(
                                &mut encoder,
                                target,
                                wgpu::LoadOp::Load,
                                &self.resources().globals_bind_group,
                            );
                            pass.set_viewport(
                                0.0,
                                0.0,
                                viewport_width,
                                viewport_height,
                                minimum_depth,
                                maximum_depth,
                            );
                            pass.set_pipeline(&self.resources().pipelines.layer_composite);
                            pass.set_bind_group(1, &bind_group, &[]);
                            pass.draw(0..4, 0..1);
                            self.layer_pool.release(blurred);
                        }
                        continue;
                    }
                };

                match batch {
                    PrimitiveBatch::Quads(range) => {
                        quad_cursor += range.len() as u32;
                        self.draw_instances(
                            &instance_bindings.quads,
                            &self.resources().pipelines.quads,
                            instance_range(range),
                            &mut pass,
                        )
                    }
                    PrimitiveBatch::Shadows(range) => self.draw_instances(
                        &instance_bindings.shadows,
                        &self.resources().pipelines.shadows,
                        instance_range(range),
                        &mut pass,
                    ),
                    PrimitiveBatch::Paths(range) => {
                        let tiles_start = path_tile_cursor;
                        path_tile_cursor += scene.paths[range]
                            .iter()
                            .map(PaintedPath::tile_count)
                            .sum::<usize>();
                        self.draw_instances(
                            &instance_bindings.path_tiles.tiles,
                            &self.resources().pipelines.path_tiles,
                            instance_range(tiles_start..path_tile_cursor),
                            &mut pass,
                        )
                    }
                    PrimitiveBatch::Underlines(range) => self.draw_instances(
                        &instance_bindings.underlines,
                        &self.resources().pipelines.underlines,
                        instance_range(range),
                        &mut pass,
                    ),
                    PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                        self.draw_sprites(
                            &instance_bindings.monochrome_sprites,
                            texture_id,
                            &self.resources().pipelines.mono_sprites,
                            instance_range(range),
                            &mut pass,
                        )?;
                    }
                    PrimitiveBatch::SubpixelSprites { texture_id, range } => {
                        let resources = self.resources();
                        self.draw_sprites(
                            &instance_bindings.subpixel_sprites,
                            texture_id,
                            resources
                                .pipelines
                                .subpixel_sprites
                                .as_ref()
                                .unwrap_or(&resources.pipelines.mono_sprites),
                            instance_range(range),
                            &mut pass,
                        )?;
                    }
                    PrimitiveBatch::PolychromeSprites { texture_id, range } => {
                        self.draw_sprites(
                            &instance_bindings.polychrome_sprites,
                            texture_id,
                            &self.resources().pipelines.poly_sprites,
                            instance_range(range),
                            &mut pass,
                        )?;
                    }
                    // Surfaces are macOS-only for video playback and are not
                    // implemented by the WGPU renderer.
                    PrimitiveBatch::Surfaces(_surfaces) => {}
                    // Native views are only composited by the Metal renderer.
                    PrimitiveBatch::NativeViews(_) => {}
                }
            }
        }

        let submission = self
            .resources()
            .queue
            .submit(std::iter::once(encoder.finish()));
        Ok(submission)
    }

    fn ensure_depth_texture(&mut self, size: Size<DevicePixels>) {
        let width = size.width.0 as u32;
        let height = size.height.0 as u32;
        if let Some(depth_texture) = &self.depth_texture
            && depth_texture.texture.width() == width
            && depth_texture.texture.height() == height
        {
            return;
        }
        let usage = if self.transient_attachments {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TRANSIENT_ATTACHMENT
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };
        let texture = self
            .resources()
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("depth_texture"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage,
                view_formats: &[],
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.depth_texture = Some(DepthTexture { texture, view });
    }

    fn write_instances(
        &mut self,
        scene: &Scene,
        instance_offset: &mut u64,
    ) -> Result<InstanceBindings> {
        Ok(InstanceBindings {
            quads: self.write_instance_binding(
                "quads_bind_group",
                instance_offset,
                &scene.quads,
            )?,
            shadows: self.write_instance_binding(
                "shadows_bind_group",
                instance_offset,
                &scene.shadows,
            )?,
            path_tiles: self.write_path_tiles(scene, instance_offset)?,
            underlines: self.write_instance_binding(
                "underlines_bind_group",
                instance_offset,
                &scene.underlines,
            )?,
            monochrome_sprites: self.write_instance_binding(
                "monochrome_sprites_bind_group",
                instance_offset,
                &scene.monochrome_sprites,
            )?,
            subpixel_sprites: self.write_instance_binding(
                "subpixel_sprites_bind_group",
                instance_offset,
                &scene.subpixel_sprites,
            )?,
            polychrome_sprites: self.write_instance_binding(
                "polychrome_sprites_bind_group",
                instance_offset,
                &scene.polychrome_sprites,
            )?,
        })
    }

    fn create_texture_bind_group(
        &self,
        label: &str,
        texture_view: &wgpu::TextureView,
    ) -> wgpu::BindGroup {
        let resources = self.resources();
        resources
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &resources.bind_group_layouts.texture,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(texture_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&resources.atlas_sampler),
                    },
                ],
            })
    }

    /// The atlas textures `scene` samples, its offscreen layers' included.
    fn collect_texture_ids(scene: &Scene, texture_ids: &mut SmallVec<[AtlasTextureId; 8]>) {
        for batch in scene.batches() {
            let texture_id = match batch {
                PrimitiveBatch::MonochromeSprites { texture_id, .. }
                | PrimitiveBatch::SubpixelSprites { texture_id, .. }
                | PrimitiveBatch::PolychromeSprites { texture_id, .. } => texture_id,
                _ => continue,
            };
            if !texture_ids.contains(&texture_id) {
                texture_ids.push(texture_id);
            }
        }
        for layer in &scene.offscreen_layers {
            Self::collect_texture_ids(&layer.content, texture_ids);
            if let Some(mask) = &layer.mask {
                Self::collect_texture_ids(mask, texture_ids);
            }
        }
    }

    fn prepare_texture_bind_groups(&mut self, scene: &Scene) {
        let mut texture_ids = SmallVec::<[AtlasTextureId; 8]>::new();
        Self::collect_texture_ids(scene, &mut texture_ids);

        self.resources_mut()
            .atlas_texture_bind_groups
            .retain(|texture_id, _| texture_ids.contains(texture_id));

        for texture_id in texture_ids {
            let Some(texture_info) = self.atlas.get_texture_info(texture_id) else {
                self.resources_mut()
                    .atlas_texture_bind_groups
                    .remove(&texture_id);
                continue;
            };
            let is_current = self
                .resources()
                .atlas_texture_bind_groups
                .get(&texture_id)
                .is_some_and(|cached| cached.texture_generation == texture_info.generation);
            if is_current {
                continue;
            }

            let bind_group =
                self.create_texture_bind_group("atlas_texture_bind_group", &texture_info.view);
            self.resources_mut().atlas_texture_bind_groups.insert(
                texture_id,
                CachedTextureBindGroup {
                    texture_generation: texture_info.generation,
                    bind_group,
                },
            );
        }
    }

    fn draw_instances(
        &self,
        instances: &InstanceBinding,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
    ) {
        if range.is_empty() {
            return;
        }
        pass.set_pipeline(pipeline);
        pass.set_bind_group(1, &instances.bind_group, &[]);
        pass.draw(
            0..4,
            instances.first_instance + range.start..instances.first_instance + range.end,
        );
    }

    fn draw_sprites(
        &self,
        sprite_instances: &InstanceBinding,
        texture_id: AtlasTextureId,
        pipeline: &wgpu::RenderPipeline,
        range: Range<u32>,
        pass: &mut wgpu::RenderPass<'_>,
    ) -> Result<()> {
        if range.is_empty() {
            return Ok(());
        }
        let resources = self.resources();
        // The atlas has released this texture; the batch belongs to a stale
        // paint that will be replaced once its view re-renders.
        let Some(texture) = resources.atlas_texture_bind_groups.get(&texture_id) else {
            return Ok(());
        };
        pass.set_pipeline(pipeline);
        pass.set_bind_group(1, &sprite_instances.bind_group, &[]);
        pass.set_bind_group(2, &texture.bind_group, &[]);
        pass.draw(
            0..4,
            sprite_instances.first_instance + range.start
                ..sprite_instances.first_instance + range.end,
        );
        Ok(())
    }

    unsafe fn instance_bytes<T>(instances: &[T]) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(
                instances.as_ptr() as *const u8,
                std::mem::size_of_val(instances),
            )
        }
    }

    /// The alignment of an allocation of `byte_len` bytes of `stride`-sized
    /// records, and the bytes it takes up from that aligned offset.
    fn instance_allocation_layout(&self, stride: u64, byte_len: u64) -> (u64, u64) {
        // wgpu rejects zero-sized bindings, so empty primitive arrays still
        // reserve the 16-byte minimum.
        let size = byte_len.max(16);
        if self.uses_texture_instance_data {
            // The texture transport has no binding offset: the shader indexes
            // the instance texture absolutely, so each allocation must start on
            // a whole instance (a stride multiple) and a whole texel, and must
            // end on a texel boundary so the zero padding of its final partial
            // texel cannot overlap the next allocation.
            (
                least_common_multiple(self.instance_data_alignment, stride),
                size.next_multiple_of(INSTANCE_TEXTURE_TEXEL_SIZE),
            )
        } else {
            (self.instance_data_alignment.max(1), size)
        }
    }

    /// The most space `instances` can take up, including alignment padding.
    fn instance_allocation_bound<T>(&self, instances: &[T]) -> u64 {
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        let (alignment, allocation_size) =
            self.instance_allocation_layout(stride, std::mem::size_of_val(instances) as u64);
        alignment + allocation_size
    }

    /// Grows the instance data up front if `size` more bytes won't fit, so the
    /// allocations that follow land in the same buffer or texture.
    fn reserve_instance_data(&mut self, instance_offset: &mut u64, size: u64) -> Result<()> {
        if *instance_offset + size > self.instance_data_capacity {
            self.grow_instance_data(size)?;
            *instance_offset = 0;
        }
        Ok(())
    }

    fn write_instance_data<T>(
        &mut self,
        instance_offset: &mut u64,
        instances: &[T],
    ) -> Result<InstanceAllocation> {
        let data = unsafe { Self::instance_bytes(instances) };
        let stride = (std::mem::size_of::<T>() as u64).max(1);
        let (alignment, allocation_size) =
            self.instance_allocation_layout(stride, data.len() as u64);
        let mut offset = (*instance_offset).next_multiple_of(alignment);
        if offset + allocation_size > self.instance_data_capacity {
            self.grow_instance_data(allocation_size)?;
            offset = 0;
        }
        *instance_offset = offset + allocation_size;

        let first_instance = if self.uses_texture_instance_data {
            u32::try_from(offset / stride).context("instance index exceeds u32 range")?
        } else {
            0
        };

        let resources = self.resources();
        if !data.is_empty() {
            match &resources.instance_data {
                InstanceData::Storage(buffer) => resources.queue.write_buffer(buffer, offset, data),
                InstanceData::Texture { .. } => {
                    Self::write_instance_texture(resources, offset, data)
                }
            }
        }
        Ok(InstanceAllocation {
            offset,
            size: (data.len() as u64).max(16),
            first_instance,
        })
    }

    fn instance_binding_resource(
        &self,
        allocation: &InstanceAllocation,
    ) -> wgpu::BindingResource<'_> {
        match &self.resources().instance_data {
            InstanceData::Storage(buffer) => wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: allocation.offset,
                size: NonZeroU64::new(allocation.size),
            }),
            InstanceData::Texture { view, .. } => wgpu::BindingResource::TextureView(view),
        }
    }

    fn write_instance_binding<T>(
        &mut self,
        label: &str,
        instance_offset: &mut u64,
        instances: &[T],
    ) -> Result<InstanceBinding> {
        let allocation = self.write_instance_data(instance_offset, instances)?;
        let resources = self.resources();
        let bind_group = resources
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &resources.bind_group_layouts.instances,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.instance_binding_resource(&allocation),
                }],
            });
        Ok(InstanceBinding {
            bind_group,
            first_instance: allocation.first_instance,
        })
    }

    fn write_path_tiles(
        &mut self,
        scene: &Scene,
        instance_offset: &mut u64,
    ) -> Result<PathTileBinding> {
        let mut paint_data = Vec::with_capacity(scene.paths.len());
        let mut curve_data = Vec::new();
        let mut tile_data = Vec::new();
        for path in &scene.paths {
            path.append_to(&mut paint_data, &mut curve_data, &mut tile_data);
        }

        // All three arrays are bound together, so they must not be split by a
        // grow partway through.
        let reserved = self.instance_allocation_bound(&paint_data)
            + self.instance_allocation_bound(&curve_data)
            + self.instance_allocation_bound(&tile_data);
        self.reserve_instance_data(instance_offset, reserved)?;

        let paints = self.write_instance_data(instance_offset, &paint_data)?;
        let curves = self.write_instance_data(instance_offset, &curve_data)?;
        let tiles = self.write_instance_data(instance_offset, &tile_data)?;

        let resources = self.resources();
        let bind_group = if self.uses_texture_instance_data {
            resources
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("path_tiles_bind_group"),
                    layout: &resources.bind_group_layouts.path_tiles,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.instance_binding_resource(&tiles),
                    }],
                })
        } else {
            resources
                .device
                .create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("path_tiles_bind_group"),
                    layout: &resources.bind_group_layouts.path_tiles,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: self.instance_binding_resource(&tiles),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: self.instance_binding_resource(&curves),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: self.instance_binding_resource(&paints),
                        },
                    ],
                })
        };
        Ok(PathTileBinding {
            tiles: InstanceBinding {
                bind_group,
                first_instance: tiles.first_instance,
            },
            paint_base: paints.first_instance,
            curve_base: curves.first_instance,
        })
    }

    fn write_instance_texture(resources: &WgpuResources, offset: u64, data: &[u8]) {
        let InstanceData::Texture {
            texture,
            width,
            height,
            ..
        } = &resources.instance_data
        else {
            return;
        };
        let mut byte_offset = 0usize;
        let mut texel_offset = offset / INSTANCE_TEXTURE_TEXEL_SIZE;
        while byte_offset < data.len() {
            let x = (texel_offset % u64::from(*width)) as u32;
            let y = (texel_offset / u64::from(*width)) as u32;
            if y >= *height {
                // The capacity check in write_instance_binding should make this
                // unreachable. Truncating silently would leave stale bytes in the
                // texture and draw garbage for the remaining instances.
                debug_assert!(
                    false,
                    "instance texture write out of bounds: row {y} >= height {}",
                    *height
                );
                log::error!(
                    "instance texture write out of bounds; dropping {} bytes of instance data",
                    data.len() - byte_offset
                );
                return;
            }
            let available_texels = u64::from(*width - x);
            let remaining_bytes = data.len() - byte_offset;
            let complete_texels = remaining_bytes as u64 / INSTANCE_TEXTURE_TEXEL_SIZE;
            let texels = complete_texels.min(available_texels);
            if texels > 0 {
                let byte_count = (texels * INSTANCE_TEXTURE_TEXEL_SIZE) as usize;
                resources.queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d { x, y, z: 0 },
                        aspect: wgpu::TextureAspect::All,
                    },
                    &data[byte_offset..byte_offset + byte_count],
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(byte_count as u32),
                        rows_per_image: None,
                    },
                    wgpu::Extent3d {
                        width: texels as u32,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                );
                byte_offset += byte_count;
                texel_offset += texels;
                continue;
            }

            let mut final_texel = [0; INSTANCE_TEXTURE_TEXEL_SIZE as usize];
            final_texel[..remaining_bytes].copy_from_slice(&data[byte_offset..]);
            resources.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &final_texel,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(INSTANCE_TEXTURE_TEXEL_SIZE as u32),
                    rows_per_image: None,
                },
                wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
            );
            break;
        }
    }

    fn grow_instance_data(&mut self, required: u64) -> Result<()> {
        let capacity = (self.instance_data_capacity * 2)
            .max(required.next_power_of_two())
            .min(self.max_instance_data_size);
        anyhow::ensure!(
            capacity >= required,
            "instance data needs {required} bytes, above the maximum of {}",
            self.max_instance_data_size
        );
        anyhow::ensure!(
            capacity > self.instance_data_capacity,
            "frame instance data exceeds the {}-byte maximum",
            self.max_instance_data_size
        );
        log::debug!(
            "instance data grown from {} to {capacity}",
            self.instance_data_capacity
        );
        // Bind groups created earlier in the frame keep the previous buffer or
        // texture alive, so allocations written before the grow remain valid;
        // only subsequent writes land in the new allocation.
        let uses_texture_instance_data = self.uses_texture_instance_data;
        let resources = self.resources_mut();
        if uses_texture_instance_data {
            let max_texture_dimension = resources.device.limits().max_texture_dimension_2d;
            let (instance_data, actual_capacity) =
                Self::create_instance_texture(&resources.device, capacity, max_texture_dimension);
            resources.instance_data = instance_data;
            self.instance_data_capacity = actual_capacity;
        } else {
            resources.instance_data =
                InstanceData::Storage(resources.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instance_buffer"),
                    size: capacity,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            self.instance_data_capacity = capacity;
        }
        Ok(())
    }
}

impl WgpuRenderer {
    /// Mark the surface as unconfigured so rendering is skipped until a new
    /// surface is provided via [`replace_surface`](Self::replace_surface).
    ///
    /// This does **not** drop the renderer — the device, queue, atlas, and
    /// pipelines stay alive.  Use this when the native window is destroyed
    /// (e.g. Android `TerminateWindow`) but you intend to re-create the
    /// surface later without losing cached atlas textures.
    pub fn unconfigure_surface(&mut self) {
        self.state = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready { core, surface } => {
                drop(surface);
                RendererState::Unconfigured { core }
            }
            state @ (RendererState::Unconfigured { .. } | RendererState::Released) => state,
        };
    }

    /// Replace the wgpu surface with a new one (e.g. after Android destroys
    /// and recreates the native window).  Keeps the device, queue, atlas, and
    /// all pipelines intact so cached `AtlasTextureId`s remain valid.
    ///
    /// The `instance` **must** be the same [`wgpu::Instance`] that was used to
    /// create the adapter and device (i.e. from the [`WgpuContext`]).  Using a
    /// different instance will cause a "Device does not exist" panic because
    /// the wgpu device is bound to its originating instance.
    #[cfg(not(target_family = "wasm"))]
    pub fn replace_surface<W: HasWindowHandle>(
        &mut self,
        window: &W,
        config: WgpuSurfaceConfig,
        instance: &wgpu::Instance,
    ) -> anyhow::Result<()> {
        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let surface = create_surface(instance, window_handle.as_raw())?;

        let width = (config.size.width.0 as u32).max(1);
        let height = (config.size.height.0 as u32).max(1);

        let alpha_mode = if config.transparent {
            self.transparent_alpha_mode
        } else {
            self.opaque_alpha_mode
        };
        let alpha_mode_changed = alpha_mode != self.surface_config.alpha_mode;

        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface_config.alpha_mode = alpha_mode;
        if let Some(mode) = config.preferred_present_mode {
            self.surface_config.present_mode = mode;
        }

        let mut core = match std::mem::replace(&mut self.state, RendererState::Released) {
            RendererState::Ready {
                core,
                surface: old_surface,
            } => {
                drop(old_surface);
                core
            }
            RendererState::Unconfigured { core } => core,
            RendererState::Released => {
                anyhow::bail!("Cannot replace the surface: GPU resources have been released")
            }
        };
        if alpha_mode_changed {
            core.rebuild_pipelines(self.surface_config.format, alpha_mode);
        }
        surface.configure(&core.resources.device, &self.surface_config);
        self.state = RendererState::Ready { surface, core };

        Ok(())
    }

    pub fn destroy(&mut self) {
        // Release surface-bound GPU resources eagerly so the underlying native
        // window can be destroyed before the renderer itself is dropped.
        self.state = RendererState::Released;
    }

    /// Returns true if the GPU device was lost and recovery is needed.
    pub fn device_lost(&self) -> bool {
        self.device_errors.device_lost()
    }

    /// Returns true if a redraw is needed because GPU state was cleared.
    /// Calling this method clears the flag.
    pub fn needs_redraw(&mut self) -> bool {
        std::mem::take(&mut self.needs_redraw)
    }

    /// Recovers from a lost GPU device by recreating the renderer with a new context.
    ///
    /// Call this after detecting `device_lost()` returns true.
    ///
    /// This method coordinates recovery across multiple windows:
    /// - The first window to call this will recreate the shared context
    /// - Subsequent windows will adopt the already-recovered context
    #[cfg(not(target_family = "wasm"))]
    pub fn recover<W>(&mut self, window: &W) -> anyhow::Result<()>
    where
        W: HasWindowHandle + HasDisplayHandle + std::fmt::Debug + Send + Sync + Clone + 'static,
    {
        let gpu_context = self.context.as_ref().expect("recover requires gpu_context");

        // Check if another window already recovered the context
        let needs_new_context = gpu_context
            .borrow()
            .as_ref()
            .is_none_or(|ctx| ctx.device_lost());

        let window_handle = window
            .window_handle()
            .map_err(|e| anyhow::anyhow!("Failed to get window handle: {e}"))?;

        let config = WgpuSurfaceConfig {
            size: gpui::Size {
                width: gpui::DevicePixels(self.surface_config.width as i32),
                height: gpui::DevicePixels(self.surface_config.height as i32),
            },
            transparent: self.surface_config.alpha_mode != wgpu::CompositeAlphaMode::Opaque,
            preferred_present_mode: Some(self.surface_config.present_mode),
        };

        let surface = if needs_new_context {
            log::warn!("GPU device lost, recreating context...");

            // Drop old resources to release Arc<Device>/Arc<Queue> and GPU resources
            self.state = RendererState::Released;
            *gpu_context.borrow_mut() = None;

            // Wait briefly for the GPU driver to stabilize, then try to
            // recreate the context without software renderers. If this fails
            // the caller should request another frame and retry — the real GPU
            // may need more time to come back (e.g. after suspend/resume).
            std::thread::sleep(std::time::Duration::from_millis(350));

            let instance = WgpuContext::instance(Some(Box::new(window.clone())));
            let surface = create_surface(&instance, window_handle.as_raw())?;
            let new_context = WgpuContext::new_rejecting_software(
                instance,
                &surface,
                &config,
                self.compositor_gpu,
            )?;
            *gpu_context.borrow_mut() = Some(new_context);
            surface
        } else {
            let ctx_ref = gpu_context.borrow();
            let instance = &ctx_ref.as_ref().unwrap().instance;
            create_surface(instance, window_handle.as_raw())?
        };

        let gpu_context = Rc::clone(gpu_context);
        let ctx_ref = gpu_context.borrow();
        let context = ctx_ref.as_ref().expect("context should exist");

        self.state = RendererState::Released;
        self.atlas.handle_device_lost(context);

        let is_bgr = self.is_bgr;
        *self = Self::new_internal(
            Some(gpu_context.clone()),
            context,
            surface,
            config,
            needs_new_context,
            self.compositor_gpu,
            self.atlas.clone(),
        )?;
        self.set_subpixel_layout(is_bgr);

        log::info!("GPU recovery complete");
        Ok(())
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
struct HeadlessRenderTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl HeadlessRenderTarget {
    fn size(&self) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(self.texture.width() as i32),
            height: DevicePixels(self.texture.height() as i32),
        }
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
pub struct WgpuHeadlessRenderer {
    context: WgpuContext,
    core: WgpuRendererCore,
    render_target: Option<HeadlessRenderTarget>,
    observed_error_generation: u64,
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl WgpuHeadlessRenderer {
    pub fn new() -> anyhow::Result<Self> {
        let (context, target_format) = WgpuContext::new_headless()?;
        // The device may be shared with earlier renderers; observe only errors raised from
        // here on, including any while this renderer builds its pipelines.
        let observed_error_generation = context.errors().current_generation();
        let atlas = Arc::new(WgpuAtlas::from_context(&context));
        let core = WgpuRendererCore::new(
            &context,
            atlas,
            target_format,
            wgpu::CompositeAlphaMode::Opaque,
        );

        Ok(Self {
            context,
            core,
            render_target: None,
            observed_error_generation,
        })
    }

    fn ensure_render_target(&mut self, size: Size<DevicePixels>) -> anyhow::Result<()> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid headless render target size: {size:?}"
        );
        anyhow::ensure!(
            size.width.0 as u32 <= self.core.max_texture_size
                && size.height.0 as u32 <= self.core.max_texture_size,
            "headless render target size {size:?} exceeds maximum texture dimension {}",
            self.core.max_texture_size
        );
        if self
            .render_target
            .as_ref()
            .is_some_and(|target| target.size() == size)
        {
            return Ok(());
        }

        let texture = self
            .core
            .resources
            .device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("headless_render_target"),
                size: wgpu::Extent3d {
                    width: size.width.0 as u32,
                    height: size.height.0 as u32,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.core.target_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.render_target = Some(HeadlessRenderTarget { texture, view });
        Ok(())
    }

    fn check_gpu_errors(&mut self) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.context.device_lost(),
            "GPU device was lost during headless rendering"
        );
        if let Some(error) = self
            .context
            .errors()
            .observe_error(&mut self.observed_error_generation)
        {
            anyhow::bail!("GPU error during headless rendering: {error}");
        }
        Ok(())
    }

    fn render(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.check_gpu_errors()?;
        self.ensure_render_target(size)?;
        let view = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?
            .view
            .clone();
        self.core
            .render_frame(scene, &view, size, wgpu::Color::BLACK)?;
        Ok(())
    }

    /// Copies the current render target back to the CPU. Dimensions come from the
    /// target texture itself, so the copy can never disagree with what was rendered.
    fn read_image(&mut self) -> anyhow::Result<image::RgbaImage> {
        let target = self
            .render_target
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("Headless render target was not created"))?;
        let width = target.texture.width();
        let height = target.texture.height();
        let bytes_per_row = width
            .checked_mul(4)
            .ok_or_else(|| anyhow::anyhow!("Headless render target row size overflowed"))?;
        let padded_bytes_per_row = bytes_per_row
            .checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            .ok_or_else(|| anyhow::anyhow!("Headless padded row size overflowed"))?;
        let buffer_size = u64::from(padded_bytes_per_row)
            .checked_mul(u64::from(height))
            .ok_or_else(|| anyhow::anyhow!("Headless readback buffer size overflowed"))?;
        anyhow::ensure!(
            buffer_size <= self.core.resources.device.limits().max_buffer_size,
            "Headless readback buffer size {buffer_size} exceeds maximum buffer size {}",
            self.core.resources.device.limits().max_buffer_size
        );
        let readback_buffer = self
            .core
            .resources
            .device
            .create_buffer(&wgpu::BufferDescriptor {
                label: Some("headless_readback_buffer"),
                size: buffer_size,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
        let mut encoder =
            self.core
                .resources
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("headless_readback_encoder"),
                });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback_buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bytes_per_row),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self
            .core
            .resources
            .queue
            .submit(std::iter::once(encoder.finish()));
        let (sender, receiver) = std::sync::mpsc::channel();
        readback_buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |result| {
                if sender.send(result).is_err() {
                    log::error!("Headless readback receiver was dropped before mapping completed");
                }
            });
        self.core
            .resources
            .device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .map_err(|error| anyhow::anyhow!("Failed to wait for headless rendering: {error}"))?;
        receiver
            .recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|error| anyhow::anyhow!("Failed to receive headless mapping result: {error}"))?
            .map_err(|error| anyhow::anyhow!("Failed to map headless readback buffer: {error}"))?;
        self.check_gpu_errors()?;

        let mapped_data = readback_buffer.slice(..).get_mapped_range()?;
        let pixel_capacity = usize::try_from(u64::from(bytes_per_row) * u64::from(height))
            .map_err(|_| anyhow::anyhow!("Headless image size exceeds addressable memory"))?;
        let mut pixels = Vec::with_capacity(pixel_capacity);
        for row in mapped_data
            .chunks_exact(padded_bytes_per_row as usize)
            .take(height as usize)
        {
            pixels.extend_from_slice(&row[..bytes_per_row as usize]);
        }
        drop(mapped_data);
        readback_buffer.unmap();

        if self.core.target_format == wgpu::TextureFormat::Bgra8Unorm {
            for pixel in pixels.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }

        image::RgbaImage::from_raw(width, height, pixels)
            .ok_or_else(|| anyhow::anyhow!("Failed to create image from headless pixel data"))
    }
}

#[cfg(all(
    not(target_family = "wasm"),
    any(test, feature = "bench-support", feature = "test-support")
))]
impl gpui::PlatformHeadlessRenderer for WgpuHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> anyhow::Result<image::RgbaImage> {
        self.render(scene, size)?;
        self.read_image()
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> anyhow::Result<()> {
        self.render(scene, size)
    }

    fn sprite_atlas(&self) -> Arc<dyn gpui::PlatformAtlas> {
        self.core.atlas.clone()
    }
}

/// What a pass draws into: the frame or a layer's texture (Astryx patch R3).
struct PassTarget<'a> {
    view: &'a wgpu::TextureView,
    depth_view: &'a wgpu::TextureView,
    /// The viewport, from the target's top-left.
    size: Size<DevicePixels>,
    /// Where the target's top-left pixel is in the window's device pixels.
    origin: [f32; 2],
    /// The size of the whole texture when `view` can also be sampled, as a
    /// backdrop blur reads it (Astryx patch R2): a layer's or a frame drawn aside.
    sampled_size: Option<[f32; 2]>,
}

/// Starts a scene's render pass into `target`, clearing it or loading what it
/// holds (a pass after a backdrop blur, Astryx patch R2), with a fresh depth
/// buffer and the globals bound.
fn begin_scene_pass<'e>(
    encoder: &'e mut wgpu::CommandEncoder,
    target: &PassTarget<'_>,
    load: wgpu::LoadOp<wgpu::Color>,
    globals: &wgpu::BindGroup,
) -> wgpu::RenderPass<'e> {
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("main_pass"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: target.view,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: target.depth_view,
            depth_ops: Some(wgpu::Operations {
                load: wgpu::LoadOp::Clear(0.0),
                store: wgpu::StoreOp::Discard,
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    });
    pass.set_bind_group(0, globals, &[]);
    // A layer's texture can be larger than the region it covers.
    pass.set_viewport(
        0.0,
        0.0,
        target.size.width.0 as f32,
        target.size.height.0 as f32,
        0.0,
        1.0,
    );
    pass
}

/// The region of `target` behind a backdrop blur, in the target's pixels: its
/// bounds widened to whole pixels and clamped to the target, as origin and size.
/// `None` when nothing of it would show (Astryx patch R2).
fn backdrop_region(blur: &BackdropBlur, target: &PassTarget<'_>) -> Option<[u32; 4]> {
    let bounds = blur.bounds;
    let clip = blur.content_mask.bounds;
    let visible = bounds.origin.x.0.max(clip.origin.x.0)
        < (bounds.origin.x.0 + bounds.size.width.0).min(clip.origin.x.0 + clip.size.width.0)
        && bounds.origin.y.0.max(clip.origin.y.0)
            < (bounds.origin.y.0 + bounds.size.height.0).min(clip.origin.y.0 + clip.size.height.0);
    if !visible || blur.is_identity() || blur.opacity <= 0.0 {
        return None;
    }
    let [origin_x, origin_y] = target.origin;
    let x0 = (bounds.origin.x.0 - origin_x).floor().max(0.0);
    let y0 = (bounds.origin.y.0 - origin_y).floor().max(0.0);
    let x1 = (bounds.origin.x.0 + bounds.size.width.0 - origin_x)
        .ceil()
        .min(target.size.width.0 as f32);
    let y1 = (bounds.origin.y.0 + bounds.size.height.0 - origin_y)
        .ceil()
        .min(target.size.height.0 as f32);
    if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
        return None;
    }
    Some([x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32])
}

/// A texture an offscreen layer is drawn into, with its depth buffer.
struct LayerTexture {
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    _depth_texture: wgpu::Texture,
    depth_view: wgpu::TextureView,
    width: u32,
    height: u32,
    last_used_frame: u64,
}

/// A layer drawn this frame, ready to composite.
struct RenderedLayer {
    color: LayerTexture,
    mask: Option<LayerTexture>,
}

/// Layer textures kept between frames, so a layer that animates reuses its
/// texture instead of creating one every frame. Sizes are rounded up so
/// layers that grow a little still fit; textures unused for a while are
/// dropped.
#[derive(Default)]
struct LayerTexturePool {
    free: Vec<LayerTexture>,
    frame: u64,
}

/// How many frames an unused layer texture is kept.
const LAYER_TEXTURE_IDLE_FRAMES: u64 = 120;
/// Texture sizes are multiples of this.
const LAYER_TEXTURE_GRANULARITY: u32 = 64;

impl LayerTexturePool {
    fn begin_frame(&mut self) {
        self.frame += 1;
    }

    fn end_frame(&mut self) {
        let frame = self.frame;
        self.free
            .retain(|texture| frame - texture.last_used_frame <= LAYER_TEXTURE_IDLE_FRAMES);
    }

    fn clear(&mut self) {
        self.free.clear();
    }

    /// A texture at least `width` by `height`, from the pool when one fits
    /// without wasting much of it.
    fn acquire(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        width: u32,
        height: u32,
        max_size: u32,
    ) -> LayerTexture {
        let round = |size: u32| {
            size.next_multiple_of(LAYER_TEXTURE_GRANULARITY)
                .min(max_size)
                .max(size)
        };
        let (rounded_width, rounded_height) = (round(width), round(height));
        let area = |texture: &LayerTexture| texture.width as u64 * texture.height as u64;
        // Fits, without more than twice the rounded size on either side.
        let best = self
            .free
            .iter()
            .enumerate()
            .filter(|(_, texture)| {
                texture.width >= width
                    && texture.height >= height
                    && texture.width <= rounded_width * 2
                    && texture.height <= rounded_height * 2
            })
            .min_by_key(|(_, texture)| area(texture))
            .map(|(index, _)| index);
        if let Some(index) = best {
            return self.free.swap_remove(index);
        }
        let (width, height) = (rounded_width, rounded_height);
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layer_texture"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let depth_texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("layer_depth_texture"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        LayerTexture {
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            _texture: texture,
            depth_view: depth_texture.create_view(&wgpu::TextureViewDescriptor::default()),
            _depth_texture: depth_texture,
            width,
            height,
            last_used_frame: 0,
        }
    }

    fn release(&mut self, mut texture: LayerTexture) {
        texture.last_used_frame = self.frame;
        self.free.push(texture);
    }
}

/// The `LayerParams` uniform of `shaders.wgsl`.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct LayerParams {
    region: [f32; 4],
    texture_size: [f32; 2],
    opacity: f32,
    brightness: f32,
    matrix: [f32; 4],
    translation: [f32; 2],
    grayscale: f32,
    mask_stop_count: u32,
    clip: [f32; 4],
    mask_gradient: [f32; 4],
    mask_stops: [[f32; 4]; 4],
    blur_direction: [f32; 2],
    blur_sigma: f32,
    /// 1 when the blur mirrors the region's pixels beyond its edges, as a
    /// backdrop's are (Astryx patches R2, R35), rather than reading transparency.
    blur_mirror: f32,
    mask_texture_size: [f32; 2],
    /// How far before the region the texture starts, or a blur pass's
    /// destination: a reduced backdrop's mirrored border (Astryx patch R35).
    padding: [f32; 2],
    /// The rounded rectangle the composite is clipped to, in its content's
    /// device pixels (a backdrop blur's element, Astryx patch R2); none when its
    /// width is zero.
    shape: [f32; 4],
    /// The shape's corner radii, clockwise from the top left.
    corner_radii: [f32; 4],
    /// How many source pixels a blur pass's destination pixel spans: 2 when it
    /// halves a backdrop's copy, else 1 (Astryx patch R35).
    blur_scale: f32,
    /// CSS `saturate()` and `contrast()` on the composite; 1 for none (Astryx
    /// patch R35).
    saturation: f32,
    contrast: f32,
    pad3: f32,
}

impl Default for LayerParams {
    fn default() -> Self {
        Self {
            region: [0.0; 4],
            texture_size: [1.0; 2],
            opacity: 1.0,
            brightness: 1.0,
            matrix: [1.0, 0.0, 0.0, 1.0],
            translation: [0.0; 2],
            grayscale: 0.0,
            mask_stop_count: 0,
            clip: [0.0; 4],
            mask_gradient: [0.0; 4],
            mask_stops: [[0.0; 4]; 4],
            blur_direction: [0.0; 2],
            blur_sigma: 0.0,
            blur_mirror: 0.0,
            mask_texture_size: [1.0; 2],
            padding: [0.0; 2],
            shape: [0.0; 4],
            corner_radii: [0.0; 4],
            blur_scale: 1.0,
            saturation: 1.0,
            contrast: 1.0,
            pad3: 0.0,
        }
    }
}

/// A gradient mask's stops as the shader reads them: two `(parameter, alpha)`
/// pairs in each vector.
fn paired_mask_stops(stops: &[[f32; 2]; MAX_LAYER_MASK_STOPS]) -> [[f32; 4]; 4] {
    let mut paired = [[0.0; 4]; 4];
    for (index, stop) in stops.iter().enumerate() {
        let pair = &mut paired[index / 2];
        pair[(index % 2) * 2] = stop[0];
        pair[(index % 2) * 2 + 1] = stop[1];
    }
    paired
}

impl LayerParams {
    fn for_composite(
        composite: &LayerComposite,
        layer: &OffscreenLayer,
        texture: &LayerTexture,
        mask: Option<&LayerTexture>,
    ) -> Self {
        let filter = &layer.filter;
        let [[a, b], [c, d]] = composite.transformation.rotation_scale;
        let mask_stops = paired_mask_stops(&filter.mask_stops);
        let clip = composite.content_mask.bounds;
        Self {
            region: [
                composite.bounds.origin.x.0,
                composite.bounds.origin.y.0,
                composite.bounds.size.width.0,
                composite.bounds.size.height.0,
            ],
            texture_size: [texture.width as f32, texture.height as f32],
            opacity: filter.opacity,
            brightness: filter.brightness,
            matrix: [a, b, c, d],
            translation: composite.transformation.translation,
            grayscale: filter.grayscale,
            mask_stop_count: filter.mask_stop_count,
            clip: [
                clip.origin.x.0,
                clip.origin.y.0,
                clip.size.width.0,
                clip.size.height.0,
            ],
            mask_gradient: [
                filter.mask_gradient[0],
                filter.mask_gradient[1],
                filter.mask_gradient[2],
                if mask.is_some() { 1.0 } else { 0.0 },
            ],
            mask_stops,
            mask_texture_size: mask
                .map_or([1.0; 2], |mask| [mask.width as f32, mask.height as f32]),
            ..Self::default()
        }
    }

    /// Draws a blurred backdrop (Astryx patches R2, R35) from `texture` over `region`
    /// (in the content's device pixels), recolored, clipped to the blur's content mask
    /// and rounded rectangle, faded by its opacity and its linear mask. A reduced copy
    /// (`plan`) is read at the region's pixels scaled down, past its border, with
    /// linear filtering.
    fn for_backdrop(
        blur: &BackdropBlur,
        region: [f32; 4],
        texture: &LayerTexture,
        plan: BackdropBlurPlan,
    ) -> Self {
        let clip = blur.content_mask.bounds;
        let bounds = blur.bounds;
        let radii = blur.corner_radii;
        let scale = plan.scale() as f32;
        Self {
            region,
            texture_size: [texture.width as f32 * scale, texture.height as f32 * scale],
            padding: [plan.padding as f32; 2],
            opacity: blur.opacity,
            brightness: blur.brightness,
            contrast: blur.contrast,
            saturation: blur.saturation,
            mask_stop_count: blur.mask_stop_count,
            clip: [
                clip.origin.x.0,
                clip.origin.y.0,
                clip.size.width.0,
                clip.size.height.0,
            ],
            mask_gradient: [
                blur.mask_gradient[0],
                blur.mask_gradient[1],
                blur.mask_gradient[2],
                0.0,
            ],
            mask_stops: paired_mask_stops(&blur.mask_stops),
            shape: [
                bounds.origin.x.0,
                bounds.origin.y.0,
                bounds.size.width.0,
                bounds.size.height.0,
            ],
            corner_radii: [
                radii.top_left.0,
                radii.top_right.0,
                radii.bottom_right.0,
                radii.bottom_left.0,
            ],
            ..Self::default()
        }
    }
}

fn instance_range(range: Range<usize>) -> Range<u32> {
    range.start as u32..range.end as u32
}

#[cfg(not(target_family = "wasm"))]
fn create_surface(
    instance: &wgpu::Instance,
    raw_window_handle: raw_window_handle::RawWindowHandle,
) -> anyhow::Result<wgpu::Surface<'static>> {
    unsafe {
        instance
            .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                // Fall back to the display handle already provided via InstanceDescriptor::display.
                raw_display_handle: None,
                raw_window_handle,
            })
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
}

struct RenderingParameters {
    gamma_ratios: [f32; 4],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
}

impl RenderingParameters {
    fn new() -> Self {
        use std::env;

        let gamma = env::var("ZED_FONTS_GAMMA")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.8_f32)
            .clamp(1.0, 2.2);
        let gamma_ratios = get_gamma_correction_ratios(gamma);

        let grayscale_enhanced_contrast = env::var("ZED_FONTS_GRAYSCALE_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(1.0_f32)
            .max(0.0);

        let subpixel_enhanced_contrast = env::var("ZED_FONTS_SUBPIXEL_ENHANCED_CONTRAST")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.5_f32)
            .max(0.0);

        Self {
            gamma_ratios,
            grayscale_enhanced_contrast,
            subpixel_enhanced_contrast,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        BorderStyle, ColorSpace, ContentMask, Corners, Edges, Hsla, MonochromeSprite, PathCurve,
        PathPaint, PathTile, Point, PolychromeSprite, Quad, Shadow, Size, SubpixelSprite,
        Underline, linear_color_stop, linear_gradient,
    };
    #[cfg(target_os = "linux")]
    use gpui::{DevicePixels, PlatformHeadlessRenderer, Scene};

    #[cfg(target_os = "linux")]
    fn device_size(width: i32, height: i32) -> Size<DevicePixels> {
        Size {
            width: DevicePixels(width),
            height: DevicePixels(height),
        }
    }

    #[cfg(target_os = "linux")]
    fn solid_quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
        let bounds = Bounds {
            origin: Point {
                x: x.into(),
                y: y.into(),
            },
            size: Size {
                width: width.into(),
                height: height.into(),
            },
        };
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            border_color: color,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        }
    }

    /// Channels are compared with a small tolerance so the assertions hold across
    /// drivers without pinning exact rasterizer output.
    #[cfg(target_os = "linux")]
    fn assert_pixel(image: &image::RgbaImage, x: u32, y: u32, expected: [u8; 4]) {
        let actual = image.get_pixel(x, y).0;
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 3),
            "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
        );
    }

    #[cfg(target_os = "linux")]
    const RED: [u8; 4] = [255, 0, 0, 255];
    #[cfg(target_os = "linux")]
    const BLUE: [u8; 4] = [0, 0, 255, 255];
    #[cfg(target_os = "linux")]
    const BLACK: [u8; 4] = [0, 0, 0, 255];

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_draws_quads_with_distinct_colors() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(0.0, 0.0, 32.0, 32.0, gpui::red()));
        scene.insert_primitive(solid_quad(32.0, 0.0, 32.0, 32.0, gpui::blue()));
        scene.finish();

        let image = renderer.render_scene_to_image(&scene, device_size(64, 32))?;
        assert_eq!(image.dimensions(), (64, 32));
        assert_pixel(&image, 8, 16, RED);
        assert_pixel(&image, 24, 16, RED);
        assert_pixel(&image, 40, 16, BLUE);
        assert_pixel(&image, 56, 16, BLUE);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_captures_each_requested_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let mut scene = Scene::default();
        scene.insert_primitive(solid_quad(2.0, 2.0, 4.0, 3.0, gpui::red()));
        scene.finish();

        // 13 px rows are 52 bytes, forcing readback to strip copy-row padding.
        let image = renderer.render_scene_to_image(&scene, device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert_pixel(&image, 0, 0, BLACK);
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 12, 6, BLACK);

        let image = renderer.render_scene_to_image(&scene, device_size(17, 9))?;
        assert_eq!(image.dimensions(), (17, 9));
        assert_pixel(&image, 3, 3, RED);
        assert_pixel(&image, 16, 8, BLACK);

        let image = renderer.render_scene_to_image(&Scene::default(), device_size(13, 7))?;
        assert_eq!(image.dimensions(), (13, 7));
        assert!(image.pixels().all(|pixel| pixel.0 == BLACK));
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_reuses_target_for_same_size() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let target_texture = |renderer: &WgpuHeadlessRenderer| {
            renderer
                .render_target
                .as_ref()
                .map(|target| target.texture.clone())
        };

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        let first = target_texture(&renderer);
        assert!(first.is_some());

        renderer.render_scene(&Scene::default(), device_size(16, 16))?;
        assert_eq!(target_texture(&renderer), first);

        renderer.render_scene(&Scene::default(), device_size(16, 17))?;
        assert_ne!(target_texture(&renderer), first);
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn headless_renderer_rejects_invalid_sizes() -> anyhow::Result<()> {
        let mut renderer = WgpuHeadlessRenderer::new()?;
        let too_large = renderer.core.max_texture_size as i32 + 1;

        for size in [
            device_size(0, 8),
            device_size(8, 0),
            device_size(-1, 8),
            device_size(too_large, 8),
        ] {
            assert!(
                renderer.render_scene(&Scene::default(), size).is_err(),
                "{size:?} should be rejected"
            );
            assert!(
                renderer
                    .render_scene_to_image(&Scene::default(), size)
                    .is_err(),
                "{size:?} should be rejected"
            );
        }

        // Rejection must leave the renderer usable.
        let image = renderer.render_scene_to_image(&Scene::default(), device_size(4, 4))?;
        assert_eq!(image.dimensions(), (4, 4));
        Ok(())
    }

    #[test]
    fn webgl_shader_is_valid_wgsl_without_storage_buffers() {
        assert!(!WEBGL_SHADERS.contains("var<storage"));
        validate_wgsl(WEBGL_SHADERS, naga::valid::Capabilities::empty());
    }

    #[test]
    fn storage_buffer_shader_is_valid_wgsl() {
        validate_wgsl(STORAGE_BUFFER_SHADERS, naga::valid::Capabilities::empty());
    }

    #[test]
    fn subpixel_storage_buffer_shader_is_valid_wgsl() {
        validate_wgsl(
            SUBPIXEL_STORAGE_BUFFER_SHADERS,
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }

    #[test]
    fn subpixel_webgl_shader_is_valid_wgsl_without_storage_buffers() {
        assert!(!SUBPIXEL_WEBGL_SHADERS.contains("var<storage"));
        validate_wgsl(
            SUBPIXEL_WEBGL_SHADERS,
            naga::valid::Capabilities::DUAL_SOURCE_BLENDING,
        );
    }

    fn validate_wgsl(source: &str, capabilities: naga::valid::Capabilities) {
        let module = naga::front::wgsl::parse_str(source).expect("shader should parse");
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), capabilities)
            .validate(&module)
            .expect("shader should validate");
    }

    /// Astryx patch R67: the programs `create_pipelines` links on WebGL2 (name, vertex entry
    /// point, fragment entry point), in its order. Dual-source blending, and so the subpixel
    /// pipeline, is never there.
    const WEBGL_PROGRAMS: [(&str, &str, &str); 10] = [
        ("quads", "vs_quad", "fs_quad"),
        ("opaque_quads", "vs_opaque_quad", "fs_opaque_quad"),
        ("shadows", "vs_shadow", "fs_shadow"),
        ("path_tiles", "vs_path_tile", "fs_path_tile"),
        ("underlines", "vs_underline", "fs_underline"),
        ("mono_sprites", "vs_mono_sprite", "fs_mono_sprite"),
        ("poly_sprites", "vs_poly_sprite", "fs_poly_sprite"),
        ("surfaces", "vs_surface", "fs_surface"),
        (
            "layer_composite",
            "vs_layer_composite",
            "fs_layer_composite",
        ),
        ("layer_blur", "vs_layer_blur", "fs_layer_blur"),
    ];

    /// The GLSL wgpu-hal's GLES backend gives a WebGL2 context for each of `WEBGL_PROGRAMS`:
    /// what its `create_shader` does with the module wgpu-core validated (the same naga
    /// revision; GLSL ES 3.00 for WebGL, the writer flags of its `create_pipeline_layout`
    /// on a context without `GL_EXT_texture_shadow_lod` or desktop GL's draw parameters,
    /// and no bounds checks). GLSL ES 3.00 has no explicit bindings, so the binding map
    /// writes nothing and is left empty.
    fn webgl_program_sources() -> Vec<(&'static str, String, String)> {
        use naga::back::glsl;
        use naga::proc::{BoundsCheckPolicies, BoundsCheckPolicy};
        let module = naga::front::wgsl::parse_str(WEBGL_SHADERS).expect("shader should parse");
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .expect("shader should validate");
        let options = glsl::Options {
            version: glsl::Version::Embedded {
                version: 300,
                is_webgl: true,
            },
            writer_flags: glsl::WriterFlags::ADJUST_COORDINATE_SPACE
                | glsl::WriterFlags::FORCE_POINT_SIZE,
            binding_map: glsl::BindingMap::default(),
            zero_initialize_workgroup_memory: true,
        };
        let policies = BoundsCheckPolicies {
            index: BoundsCheckPolicy::Unchecked,
            buffer: BoundsCheckPolicy::Unchecked,
            image_load: BoundsCheckPolicy::Unchecked,
            binding_array: BoundsCheckPolicy::Unchecked,
        };
        let write = |stage: naga::ShaderStage, entry_point: &str| {
            let (module, info) = naga::back::pipeline_constants::process_overrides(
                &module,
                &info,
                Some((stage, entry_point)),
                &Default::default(),
            )
            .expect("overrides should resolve");
            let pipeline_options = glsl::PipelineOptions {
                shader_stage: stage,
                entry_point: entry_point.to_string(),
                multiview: None,
            };
            let mut output = String::new();
            glsl::Writer::new(
                &mut output,
                &module,
                &info,
                &options,
                &pipeline_options,
                policies,
            )
            .expect("GLSL writer should start")
            .write()
            .expect("GLSL should be written");
            output
        };
        WEBGL_PROGRAMS
            .iter()
            .map(|&(name, vertex, fragment)| {
                (
                    name,
                    write(naga::ShaderStage::Vertex, vertex),
                    write(naga::ShaderStage::Fragment, fragment),
                )
            })
            .collect()
    }

    /// `web/webgl_programs.json`, which a page loading the WebGL2 module hands to
    /// `web/webgl_prewarm.js`.
    fn webgl_programs_json() -> String {
        let programs = webgl_program_sources()
            .into_iter()
            .map(|(name, vertex, fragment)| {
                serde_json::json!({ "name": name, "vertex": vertex, "fragment": fragment })
            })
            .collect::<Vec<_>>();
        // FNV-1a over the sources: what a page remembers having compiled.
        let hash = programs
            .iter()
            .flat_map(|program| [&program["vertex"], &program["fragment"]])
            .flat_map(|source| source.as_str().unwrap_or_default().bytes())
            .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
        let file = serde_json::json!({
            "about": "GPUI's WebGL2 programs as wgpu's GLES backend writes them (Astryx patch R67). Generated by gpui_wgpu's test webgl_programs_file_is_current; do not edit.",
            "hash": format!("{hash:016x}"),
            "programs": programs,
        });
        serde_json::to_string_pretty(&file).expect("JSON") + "\n"
    }

    #[test]
    fn webgl_programs_match_create_pipelines() {
        // Line endings as the checkout has them (CRLF on a Windows checkout with autocrlf).
        let source = include_str!("wgpu_renderer.rs").replace("\r\n", "\n");
        let start = source
            .find("fn create_pipelines(")
            .expect("create_pipelines");
        let body = &source[start..];
        let body = &body[..body.find("\n    }\n").expect("its end")];
        // Every string literal in it, in order: a pipeline's name comes before its entry points.
        let literals = body.split('"').skip(1).step_by(2).collect::<Vec<_>>();
        let mut found = Vec::new();
        for (index, literal) in literals.iter().enumerate() {
            if literal.starts_with("vs_") {
                let fragment = literals[index + 1..]
                    .iter()
                    .find(|l| l.starts_with("fs_"))
                    .expect("a fragment entry point after each vertex one");
                if *fragment != "fs_subpixel_sprite" {
                    found.push((*literal, *fragment));
                }
            }
        }
        let listed = WEBGL_PROGRAMS
            .iter()
            .map(|&(_, vertex, fragment)| (vertex, fragment))
            .collect::<Vec<_>>();
        assert_eq!(
            found, listed,
            "WEBGL_PROGRAMS must list create_pipelines' programs; then run GPUI_UPDATE_WEBGL_PROGRAMS=1 cargo test -p gpui_wgpu --features test-support --lib webgl_programs"
        );
    }

    #[test]
    fn webgl_programs_file_is_current() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web/webgl_programs.json");
        let expected = webgl_programs_json();
        if std::env::var_os("GPUI_UPDATE_WEBGL_PROGRAMS").is_some() {
            std::fs::write(&path, &expected).expect("write web/webgl_programs.json");
            return;
        }
        let actual = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .replace("\r\n", "\n");
        assert!(
            actual == expected,
            "web/webgl_programs.json is not what naga writes for the WebGL2 shaders: run GPUI_UPDATE_WEBGL_PROGRAMS=1 cargo test -p gpui_wgpu --features test-support --lib webgl_programs"
        );
    }

    #[test]
    fn webgl_record_sizes_match_shader_word_strides() {
        assert_eq!(std::mem::size_of::<Quad>(), 40 * 4);
        assert_eq!(std::mem::size_of::<Shadow>(), 28 * 4);
        assert_eq!(std::mem::size_of::<PathTile>(), 14 * 4);
        assert_eq!(std::mem::size_of::<PathCurve>(), 10 * 4);
        assert_eq!(std::mem::size_of::<PathPaint>(), 28 * 4);
        assert_eq!(std::mem::size_of::<Underline>(), 16 * 4);
        assert_eq!(std::mem::size_of::<MonochromeSprite>(), 28 * 4);
        assert_eq!(std::mem::size_of::<SubpixelSprite>(), 28 * 4);
        assert_eq!(std::mem::size_of::<PolychromeSprite>(), 24 * 4);
    }

    #[test]
    fn webgl_quad_layout_matches_fixed_decoder() {
        let quad = Quad {
            order: 41,
            border_style: BorderStyle::Dashed,
            bounds: Bounds {
                origin: Point {
                    x: 1.0.into(),
                    y: 2.0.into(),
                },
                size: Size {
                    width: 3.0.into(),
                    height: 4.0.into(),
                },
            },
            content_mask: ContentMask {
                bounds: Bounds {
                    origin: Point {
                        x: 5.0.into(),
                        y: 6.0.into(),
                    },
                    size: Size {
                        width: 7.0.into(),
                        height: 8.0.into(),
                    },
                },
            },
            background: linear_gradient(
                11.0,
                linear_color_stop(
                    Hsla {
                        h: 12.0,
                        s: 13.0,
                        l: 14.0,
                        a: 15.0,
                    },
                    16.0,
                ),
                linear_color_stop(
                    Hsla {
                        h: 17.0,
                        s: 18.0,
                        l: 19.0,
                        a: 20.0,
                    },
                    21.0,
                ),
            )
            .color_space(ColorSpace::Oklab),
            border_color: Hsla {
                h: 22.0,
                s: 23.0,
                l: 24.0,
                a: 25.0,
            },
            corner_radii: Corners {
                top_left: 26.0.into(),
                top_right: 27.0.into(),
                bottom_right: 28.0.into(),
                bottom_left: 29.0.into(),
            },
            border_widths: Edges {
                top: 30.0.into(),
                right: 31.0.into(),
                bottom: 32.0.into(),
                left: 33.0.into(),
            },
        };

        let bytes = unsafe { WgpuRendererCore::instance_bytes(std::slice::from_ref(&quad)) };
        let words: &[u32] = bytemuck::cast_slice(bytes);
        assert_eq!(
            words,
            &[
                41,
                1,
                1.0_f32.to_bits(),
                2.0_f32.to_bits(),
                3.0_f32.to_bits(),
                4.0_f32.to_bits(),
                5.0_f32.to_bits(),
                6.0_f32.to_bits(),
                7.0_f32.to_bits(),
                8.0_f32.to_bits(),
                1,
                1,
                0,
                0,
                0,
                0,
                11.0_f32.to_bits(),
                12.0_f32.to_bits(),
                13.0_f32.to_bits(),
                14.0_f32.to_bits(),
                15.0_f32.to_bits(),
                16.0_f32.to_bits(),
                17.0_f32.to_bits(),
                18.0_f32.to_bits(),
                19.0_f32.to_bits(),
                20.0_f32.to_bits(),
                21.0_f32.to_bits(),
                0,
                22.0_f32.to_bits(),
                23.0_f32.to_bits(),
                24.0_f32.to_bits(),
                25.0_f32.to_bits(),
                26.0_f32.to_bits(),
                27.0_f32.to_bits(),
                28.0_f32.to_bits(),
                29.0_f32.to_bits(),
                30.0_f32.to_bits(),
                31.0_f32.to_bits(),
                32.0_f32.to_bits(),
                33.0_f32.to_bits(),
            ]
        );
    }
}

/// Offscreen layers (Astryx patch R3) drawn by the headless renderer and read
/// back. Windows runs them on Direct3D 12 or Vulkan through wgpu.
#[cfg(all(test, any(target_os = "linux", target_os = "windows")))]
mod layer_tests {
    use super::*;
    use gpui::{
        BorderStyle, ContentMask, Corners, DevicePixels, Edges, Hsla, LayerFilter, LayerParams,
        PlatformHeadlessRenderer, Point, Quad, Radians, Scene, Size, TransformationMatrix,
    };

    const SIZE: i32 = 32;

    fn device_size() -> Size<DevicePixels> {
        Size {
            width: DevicePixels(SIZE),
            height: DevicePixels(SIZE),
        }
    }

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<ScaledPixels> {
        Bounds {
            origin: Point {
                x: ScaledPixels(x),
                y: ScaledPixels(y),
            },
            size: Size {
                width: ScaledPixels(width),
                height: ScaledPixels(height),
            },
        }
    }

    fn quad(x: f32, y: f32, width: f32, height: f32, color: Hsla) -> Quad {
        let bounds = bounds(x, y, width, height);
        Quad {
            order: 0,
            border_style: BorderStyle::Solid,
            bounds,
            content_mask: ContentMask { bounds },
            background: color.into(),
            border_color: color,
            corner_radii: Corners::default(),
            border_widths: Edges::default(),
        }
    }

    fn params(filter: LayerFilter) -> LayerParams {
        let window = bounds(0., 0., SIZE as f32, SIZE as f32);
        let mut params = LayerParams::new(ContentMask { bounds: window }, window);
        params.filter = filter;
        params
    }

    fn render(scene: &mut Scene) -> image::RgbaImage {
        scene.finish();
        let mut renderer = match WgpuHeadlessRenderer::new() {
            Ok(renderer) => renderer,
            Err(error) => panic!("no headless GPU adapter: {error:#}"),
        };
        renderer
            .render_scene_to_image(scene, device_size())
            .expect("the scene renders")
    }

    #[track_caller]
    fn assert_pixel(image: &image::RgbaImage, x: u32, y: u32, expected: [u8; 4]) {
        let actual = image.get_pixel(x, y).0;
        assert!(
            actual
                .iter()
                .zip(expected)
                .all(|(actual, expected)| actual.abs_diff(expected) <= 4),
            "pixel ({x}, {y}) was {actual:?}, expected {expected:?}"
        );
    }

    #[test]
    fn a_layer_fades_as_one_group() {
        let mut scene = Scene::default();
        scene.push_offscreen(params(LayerFilter {
            opacity: 0.5,
            ..LayerFilter::default()
        }));
        scene.insert_primitive(quad(4., 4., 16., 16., gpui::red()));
        // Drawn over the red one: in the group only blue shows there.
        scene.insert_primitive(quad(12., 4., 16., 16., gpui::blue()));
        scene.pop_offscreen();
        let image = render(&mut scene);
        assert_pixel(&image, 8, 8, [128, 0, 0, 255]);
        assert_pixel(&image, 16, 8, [0, 0, 128, 255]);
        assert_pixel(&image, 24, 8, [0, 0, 128, 255]);
        assert_pixel(&image, 2, 2, [0, 0, 0, 255]);
    }

    #[test]
    fn a_layer_rotates_its_content() {
        let mut scene = Scene::default();
        // A bar from (14, 4) to (18, 28), turned a quarter around the center.
        let rotation = TransformationMatrix::unit()
            .translate(Point::new(ScaledPixels(16.), ScaledPixels(16.)))
            .rotate(Radians(std::f32::consts::FRAC_PI_2))
            .translate(Point::new(ScaledPixels(-16.), ScaledPixels(-16.)));
        let mut rotated = params(LayerFilter::default());
        rotated.transformation = rotation;
        scene.push_offscreen(rotated);
        scene.insert_primitive(quad(14., 4., 4., 24., gpui::red()));
        scene.pop_offscreen();
        let image = render(&mut scene);
        assert_pixel(&image, 6, 16, [255, 0, 0, 255]);
        assert_pixel(&image, 26, 16, [255, 0, 0, 255]);
        assert_pixel(&image, 16, 6, [0, 0, 0, 255]);
        assert_pixel(&image, 16, 26, [0, 0, 0, 255]);
    }

    #[test]
    fn filters_change_the_layers_colors() {
        let mut scene = Scene::default();
        scene.push_offscreen(params(LayerFilter {
            grayscale: 1.0,
            ..LayerFilter::default()
        }));
        scene.insert_primitive(quad(0., 0., 16., 32., gpui::red()));
        scene.pop_offscreen();
        scene.push_offscreen(params(LayerFilter {
            brightness: 0.5,
            ..LayerFilter::default()
        }));
        scene.insert_primitive(quad(16., 0., 16., 32., gpui::blue()));
        scene.pop_offscreen();
        let image = render(&mut scene);
        // CSS grayscale weighs red by 0.2126.
        assert_pixel(&image, 8, 16, [54, 54, 54, 255]);
        assert_pixel(&image, 24, 16, [0, 0, 128, 255]);
    }

    #[test]
    fn a_gradient_mask_fades_the_layer() {
        let mut filter = LayerFilter::default();
        // Alpha from 0 at x = 0 to 1 at x = 32.
        filter.mask_gradient = [1. / 32., 0., 0.];
        filter.mask_stops[0] = [0., 0.];
        filter.mask_stops[1] = [1., 1.];
        filter.mask_stop_count = 2;
        let mut scene = Scene::default();
        scene.push_offscreen(params(filter));
        scene.insert_primitive(quad(0., 0., 32., 32., gpui::white()));
        scene.pop_offscreen();
        let image = render(&mut scene);
        let at = |x: u32| image.get_pixel(x, 16).0[0] as f32 / 255.;
        // Fragments are sampled at pixel centers.
        assert!((at(8) - 8.5 / 32.).abs() < 0.03, "{}", at(8));
        assert!((at(24) - 24.5 / 32.).abs() < 0.03, "{}", at(24));
    }

    #[test]
    fn a_painted_mask_hides_what_it_leaves_out() {
        let mut scene = Scene::default();
        scene.push_offscreen(params(LayerFilter::default()));
        scene.insert_primitive(quad(0., 0., 32., 32., gpui::red()));
        scene.push_offscreen_mask();
        scene.insert_primitive(quad(0., 0., 16., 32., gpui::black()));
        scene.pop_offscreen_mask();
        scene.pop_offscreen();
        let image = render(&mut scene);
        assert_pixel(&image, 8, 16, [255, 0, 0, 255]);
        assert_pixel(&image, 24, 16, [0, 0, 0, 255]);
    }

    #[test]
    fn a_blur_spreads_the_layer() {
        let mut scene = Scene::default();
        scene.push_offscreen(params(LayerFilter {
            blur: 2.0,
            ..LayerFilter::default()
        }));
        scene.insert_primitive(quad(12., 12., 8., 8., gpui::white()));
        scene.pop_offscreen();
        let image = render(&mut scene);
        let red = |x: u32, y: u32| image.get_pixel(x, y).0[0];
        // Light reaches past the edge, and the center loses some.
        assert!(red(10, 16) > 20, "{}", red(10, 16));
        assert!(red(16, 16) < 250 && red(16, 16) > 150, "{}", red(16, 16));
        assert!(red(2, 2) < 3, "{}", red(2, 2));
        // Symmetric left and right.
        assert!(red(10, 16).abs_diff(red(21, 16)) <= 4);
    }

    #[test]
    fn nested_layers_multiply() {
        let mut scene = Scene::default();
        let half = LayerFilter {
            opacity: 0.5,
            ..LayerFilter::default()
        };
        scene.push_offscreen(params(half));
        scene.push_offscreen(params(half));
        scene.insert_primitive(quad(0., 0., 32., 32., gpui::white()));
        scene.pop_offscreen();
        scene.pop_offscreen();
        let image = render(&mut scene);
        assert_pixel(&image, 16, 16, [64, 64, 64, 255]);
    }

    #[test]
    fn layers_are_drawn_in_paint_order() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0., 0., 32., 32., gpui::red()));
        scene.push_offscreen(params(LayerFilter::default()));
        scene.insert_primitive(quad(0., 0., 16., 32., gpui::blue()));
        scene.pop_offscreen();
        scene.insert_primitive(quad(8., 0., 4., 32., gpui::green()));
        let image = render(&mut scene);
        assert_pixel(&image, 4, 16, [0, 0, 255, 255]);
        assert_pixel(&image, 10, 16, [0, 128, 0, 255]);
        assert_pixel(&image, 24, 16, [255, 0, 0, 255]);
    }

    #[test]
    fn layer_textures_are_reused_across_frames() {
        let mut renderer = WgpuHeadlessRenderer::new().expect("a headless GPU adapter");
        for _ in 0..3 {
            let mut scene = Scene::default();
            scene.push_offscreen(params(LayerFilter {
                blur: 1.0,
                ..LayerFilter::default()
            }));
            scene.insert_primitive(quad(4., 4., 8., 8., gpui::white()));
            scene.pop_offscreen();
            scene.finish();
            renderer
                .render_scene_to_image(&scene, device_size())
                .expect("the scene renders");
        }
        // The layer's texture and the blur's scratch one.
        assert_eq!(renderer.core.layer_pool.free.len(), 2);
    }

    // --- backdrop blurs (Astryx patch R2) --- //

    const WIDE: i32 = 64;

    fn wide_window() -> Bounds<ScaledPixels> {
        bounds(0., 0., WIDE as f32, SIZE as f32)
    }

    fn render_wide(scene: &mut Scene) -> image::RgbaImage {
        scene.finish();
        let mut renderer = WgpuHeadlessRenderer::new().expect("a headless GPU adapter");
        renderer
            .render_scene_to_image(
                scene,
                Size {
                    width: DevicePixels(WIDE),
                    height: DevicePixels(SIZE),
                },
            )
            .expect("the scene renders")
    }

    fn backdrop_blur(
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        radius: f32,
        sigma: f32,
    ) -> gpui::BackdropBlur {
        gpui::BackdropBlur {
            order: 0,
            bounds: bounds(x, y, width, height),
            content_mask: ContentMask {
                bounds: wide_window(),
            },
            corner_radii: Corners::all(ScaledPixels(radius)),
            sigma,
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            opacity: 1.0,
            mask_gradient: [0.0; 3],
            mask_stops: [[0.0; 2]; gpui::MAX_LAYER_MASK_STOPS],
            mask_stop_count: 0,
        }
    }

    /// White, with black one-pixel stripes every other column.
    fn insert_stripes(scene: &mut Scene) {
        scene.insert_primitive(quad(0., 0., WIDE as f32, SIZE as f32, gpui::white()));
        for i in 0..WIDE / 2 {
            scene.insert_primitive(quad(i as f32 * 2., 0., 1., SIZE as f32, gpui::black()));
        }
    }

    /// A rounded panel blurring the stripes, with an opaque red square in front of it.
    fn frosted_scene() -> Scene {
        let mut scene = Scene::default();
        insert_stripes(&mut scene);
        scene.insert_primitive(backdrop_blur(8., 4., 40., 20., 8., 4.));
        scene.insert_primitive(quad(25., 11., 6., 6., gpui::red()));
        scene
    }

    #[test]
    fn a_backdrop_blur_blurs_what_is_behind_it() {
        let image = render_wide(&mut frosted_scene());
        let gray = |x: u32, y: u32| image.get_pixel(x, y).0[0] as i32;
        // Inside: the stripes average out.
        for x in (12..22).chain(34..44) {
            assert!(
                (gray(x, 14) - 128).abs() < 40,
                "inside at {x}: {}",
                gray(x, 14)
            );
        }
        // Outside: the stripes stay sharp.
        assert!(gray(56, 14) < 20 || gray(56, 14) > 235);
        assert!(gray(57, 14) < 20 || gray(57, 14) > 235);
        assert_ne!(gray(56, 14) > 128, gray(57, 14) > 128);
        // The square is in front, and none of its red is in the blur around it:
        // the opaque pass didn't draw it ahead.
        assert_pixel(&image, 28, 14, [255, 0, 0, 255]);
        for (x, y) in [(22, 14), (35, 14), (28, 9), (28, 20)] {
            let [r, g, b, _] = image.get_pixel(x, y).0;
            assert!(
                (r as i32 - g as i32).abs() < 12 && (r as i32 - b as i32).abs() < 12,
                "red in the blur at {x},{y}: {r},{g},{b}"
            );
        }
        // The panel's rounded corner leaves the stripes sharp there too.
        assert!(
            gray(8, 4) < 20 || gray(8, 4) > 235,
            "corner: {}",
            gray(8, 4)
        );
        // The blur mirrors the pixels beyond its edges, so its edges don't darken.
        assert!((gray(20, 5) - 128).abs() < 40, "top edge: {}", gray(20, 5));
    }

    #[test]
    fn a_backdrop_blur_fades_with_its_mask() {
        let mut scene = Scene::default();
        insert_stripes(&mut scene);
        // Alpha from 0 at the top to 1 at the bottom.
        let mut blur = backdrop_blur(8., 0., 48., 32., 0., 4.);
        blur.mask_gradient = [0., 1. / 32., 0.];
        blur.mask_stops[0] = [0., 0.];
        blur.mask_stops[1] = [1., 1.];
        blur.mask_stop_count = 2;
        scene.insert_primitive(blur);
        let image = render_wide(&mut scene);
        // Contrast between neighboring columns: the stripes' at the top, little at the bottom.
        let contrast = |y: u32| {
            (24..40)
                .map(|x| {
                    (image.get_pixel(x, y).0[0] as i32 - image.get_pixel(x + 1, y).0[0] as i32)
                        .abs()
                })
                .sum::<i32>()
                / 16
        };
        let (top, bottom) = (contrast(1), contrast(30));
        assert!(top > 180, "top contrast {top}");
        assert!(bottom < 80, "bottom contrast {bottom}");
    }

    #[test]
    fn a_backdrop_blur_in_a_layer_reads_the_layers_texture() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0., 0., WIDE as f32, SIZE as f32, gpui::white()));
        let window = wide_window();
        scene.push_offscreen(LayerParams::new(ContentMask { bounds: window }, window));
        // Black on the left, white on the right, the edge at x = 32; the layer's
        // texture starts left of and above the window's corner.
        scene.insert_primitive(quad(16., 4., 16., 24., gpui::black()));
        scene.insert_primitive(quad(32., 4., 16., 24., gpui::white()));
        scene.insert_primitive(backdrop_blur(24., 8., 16., 16., 0., 2.));
        scene.pop_offscreen();
        let image = render_wide(&mut scene);
        let gray = |x: u32| image.get_pixel(x, 16).0[0] as i32;
        assert!(gray(25) < 40, "left: {}", gray(25));
        assert!(gray(38) > 215, "right: {}", gray(38));
        assert!((64..192).contains(&gray(32)), "edge: {}", gray(32));
        // Outside the blur, the layer's content is sharp.
        assert_pixel(&image, 20, 16, [0, 0, 0, 255]);
        assert_pixel(&image, 44, 16, [255, 255, 255, 255]);
    }

    // --- backdrop filters as Chromium draws them (Astryx patch R35) --- //

    fn render_sized(scene: &mut Scene, width: i32, height: i32) -> image::RgbaImage {
        scene.finish();
        let mut renderer = WgpuHeadlessRenderer::new().expect("a headless GPU adapter");
        renderer
            .render_scene_to_image(
                scene,
                Size {
                    width: DevicePixels(width),
                    height: DevicePixels(height),
                },
            )
            .expect("the scene renders")
    }

    /// A backdrop filter over `(x, y, width, height)` that leaves colors as they are.
    fn backdrop_filter(x: f32, y: f32, width: f32, height: f32, sigma: f32) -> gpui::BackdropBlur {
        let mut blur = backdrop_blur(x, y, width, height, 0., sigma);
        blur.content_mask = ContentMask {
            bounds: bounds(0., 0., 4096., 4096.),
        };
        blur
    }

    /// The exact Gaussian of standard deviation `sigma` across `row`, its pixels beyond
    /// either end read through `edge` (which maps an index outside to one inside).
    fn gaussian(row: &[f32], sigma: f32, edge: impl Fn(i64) -> i64) -> Vec<f32> {
        let radius = (sigma * 4.0).ceil() as i64;
        (0..row.len() as i64)
            .map(|x| {
                let (mut sum, mut total) = (0.0, 0.0);
                for k in -radius..=radius {
                    let weight = (-((k * k) as f32) / (2.0 * sigma * sigma)).exp();
                    sum += weight * row[edge(x + k) as usize];
                    total += weight;
                }
                sum / total
            })
            .collect()
    }

    /// Chromium's mirror: the pixels beyond an end are those before it, reversed.
    fn mirrored(len: usize) -> impl Fn(i64) -> i64 {
        let len = len as i64;
        move |index| {
            let index = index.rem_euclid(2 * len);
            if index < len {
                index
            } else {
                2 * len - 1 - index
            }
        }
    }

    /// Repeating the end pixels, as backdrop blurs did before patch R35.
    fn clamped(len: usize) -> impl Fn(i64) -> i64 {
        let last = len as i64 - 1;
        move |index| index.clamp(0, last)
    }

    /// Next to a sharp edge the blur keeps the color near the edge, as Chromium's mirror
    /// does: a one-pixel black line at the region's left edge, white after it and red
    /// outside. Repeating the edge pixel would darken the edge to about half.
    #[test]
    fn a_backdrop_blur_mirrors_the_pixels_at_its_edges() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0., 0., 64., 32., gpui::white()));
        scene.insert_primitive(quad(0., 0., 16., 32., gpui::red()));
        scene.insert_primitive(quad(16., 0., 1., 32., gpui::black()));
        scene.insert_primitive(backdrop_filter(16., 0., 32., 32., 4.));
        let image = render_sized(&mut scene, 64, 32);
        let row: Vec<f32> = (0..32).map(|x| if x == 0 { 0.0 } else { 1.0 }).collect();
        let mirror = gaussian(&row, 4.0, mirrored(row.len()));
        let clamp = gaussian(&row, 4.0, clamped(row.len()));
        for y in [1, 16, 30] {
            for x in 0..12 {
                let [r, g, b, _] = image.get_pixel(16 + x as u32, y).0;
                let expected = mirror[x] * 255.0;
                assert!(
                    (r as f32 - expected).abs() <= 3.0,
                    "({x}, {y}): {r}, the mirrored Gaussian's {expected:.1}"
                );
                // Nothing of the red outside is read.
                assert!(
                    r.abs_diff(g) <= 2 && r.abs_diff(b) <= 2,
                    "({x}, {y}): {r}, {g}, {b}"
                );
            }
        }
        // The case tells the two apart: about 205 at the edge mirrored, 115 clamped.
        assert!(mirror[0] * 255.0 - clamp[0] * 255.0 > 60.0);
    }

    /// A large blur (16 device pixels, its copy halved twice) stays within a few levels of
    /// the exact Gaussian, the mirrored edges included: a white band at the region's left
    /// edge, black, then white from the middle.
    #[test]
    fn a_large_backdrop_blur_stays_close_to_the_exact_gaussian() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0., 0., 192., 48., gpui::white()));
        scene.insert_primitive(quad(0., 0., 16., 48., gpui::red()));
        scene.insert_primitive(quad(176., 0., 16., 48., gpui::blue()));
        scene.insert_primitive(quad(24., 0., 72., 48., gpui::black()));
        scene.insert_primitive(backdrop_filter(16., 8., 160., 32., 16.));
        let image = render_sized(&mut scene, 192, 48);
        let row: Vec<f32> = (0..160)
            .map(|x| if (8..80).contains(&x) { 0.0 } else { 1.0 })
            .collect();
        let exact = gaussian(&row, 16.0, mirrored(row.len()));
        for y in [9, 24, 38] {
            for (x, expected) in exact.iter().enumerate() {
                let [r, g, b, _] = image.get_pixel(16 + x as u32, y).0;
                let expected = expected * 255.0;
                assert!(
                    (r as f32 - expected).abs() <= 4.0,
                    "({x}, {y}): {r}, the exact Gaussian's {expected:.1}"
                );
                assert!(
                    r.abs_diff(g) <= 2 && r.abs_diff(b) <= 2,
                    "({x}, {y}): {r}, {g}, {b}"
                );
            }
        }
        // Outside, the scene stays sharp.
        assert_pixel(&image, 8, 24, [255, 0, 0, 255]);
        assert_pixel(&image, 184, 24, [0, 0, 255, 255]);
        assert_pixel(&image, 40, 4, [0, 0, 0, 255]);
    }

    /// CSS `saturate()`, `brightness()` and `contrast()` recolor the backdrop, after its
    /// blur: rgb(160, 120, 100) under saturate(0) is its luminance, under saturate(180%)
    /// further from it.
    #[test]
    fn a_backdrop_filter_recolors_what_is_behind() {
        let mut scene = Scene::default();
        scene.insert_primitive(quad(0., 0., 96., 32., gpui::rgb(0xa07864).into()));
        let filters: [(f32, f32, fn(&mut gpui::BackdropBlur)); 6] = [
            (0., 0., |blur| blur.saturation = 0.),
            (32., 0., |blur| blur.saturation = 1.8),
            (64., 0., |blur| {
                blur.sigma = 16.;
                blur.saturation = 1.8
            }),
            (0., 16., |blur| blur.brightness = 0.5),
            (32., 16., |blur| blur.contrast = 0.5),
            (64., 16., |blur| blur.sigma = 16.),
        ];
        for (x, y, filter) in filters {
            let mut blur = backdrop_filter(x, y, 32., 16., 0.);
            filter(&mut blur);
            scene.insert_primitive(blur);
        }
        let image = render_sized(&mut scene, 96, 32);
        let near = |x: u32, y: u32, expected: [f32; 3]| {
            let actual = image.get_pixel(x, y).0;
            assert!(
                (0..3).all(|i| (actual[i] as f32 - expected[i]).abs() <= 3.0),
                "({x}, {y}) was {actual:?}, expected {expected:?}"
            );
        };
        // Luminance 0.213 * 160 + 0.715 * 120 + 0.072 * 100.
        near(16, 8, [127.1, 127.1, 127.1]);
        near(48, 8, [186.3, 114.3, 78.3]);
        // A blur of one color is that color: then saturated alike.
        near(80, 8, [186.3, 114.3, 78.3]);
        near(16, 24, [80.0, 60.0, 50.0]);
        // Half the distance from middle gray.
        near(48, 24, [143.8, 123.8, 113.8]);
        near(80, 24, [160.0, 120.0, 100.0]);
    }
}
