use std::{
    ops::Range,
    slice,
    sync::{Arc, OnceLock},
};

use anyhow::{Context, Result};
use gpui_util::ResultExt;
use windows::{
    Win32::{
        Foundation::HWND,
        Graphics::{
            Direct3D::*,
            Direct3D11::*,
            DirectComposition::*,
            DirectWrite::*,
            Dxgi::{Common::*, *},
        },
    },
    core::{HSTRING, Interface},
};

use crate::directx_renderer::shader_resources::{RawShaderBytes, ShaderModule, ShaderTarget};
use crate::*;
use gpui::*;

pub(crate) const DISABLE_DIRECT_COMPOSITION: &str = "GPUI_DISABLE_DIRECT_COMPOSITION";
const RENDER_TARGET_FORMAT: DXGI_FORMAT = DXGI_FORMAT_B8G8R8A8_UNORM;
const MAX_INSTANCE_BUFFER_SIZE: usize = 256 * 1024 * 1024;

pub(crate) struct FontInfo {
    pub gamma_ratios: [f32; 4],
    pub grayscale_enhanced_contrast: f32,
    pub subpixel_enhanced_contrast: f32,
    pub is_bgr: bool,
}

pub(crate) struct DirectXRenderer {
    hwnd: HWND,
    atlas: Arc<DirectXAtlas>,
    devices: Option<DirectXRendererDevices>,
    resources: Option<DirectXResources>,
    globals: DirectXGlobalElements,
    pipelines: DirectXRenderPipelines,
    direct_composition: Option<DirectComposition>,
    font_info: &'static FontInfo,

    width: u32,
    height: u32,

    /// Textures for offscreen layers, kept between frames (Astryx patch R3).
    layer_pool: LayerTexturePool,
    /// The viewport of the pass being drawn: the window's, or a layer's.
    pass_viewport: D3D11_VIEWPORT,

    /// Whether it draws into an offscreen texture with no window (Astryx patch R26).
    headless: bool,

    /// Whether we want to skip drwaing due to device lost events.
    ///
    /// In that case we want to discard the first frame that we draw as we got reset in the middle of a frame
    /// meaning we lost all the allocated gpu textures and scene resources.
    skip_draws: bool,
}

/// Direct3D objects
#[derive(Clone)]
pub(crate) struct DirectXRendererDevices {
    pub(crate) adapter: IDXGIAdapter1,
    pub(crate) dxgi_factory: IDXGIFactory6,
    pub(crate) device: ID3D11Device,
    pub(crate) device_context: ID3D11DeviceContext,
    device_context1: Option<ID3D11DeviceContext1>,
    dxgi_device: Option<IDXGIDevice>,
    annotation: Option<ID3DUserDefinedAnnotation>,
}

struct DirectXResources {
    // Direct3D rendering objects
    /// None for a headless renderer, which draws into an offscreen texture (Astryx patch
    /// R26).
    swap_chain: Option<IDXGISwapChain1>,
    render_target: Option<ID3D11Texture2D>,
    render_target_view: Option<ID3D11RenderTargetView>,
    depth_stencil_texture: ID3D11Texture2D,
    depth_stencil_view: Option<ID3D11DepthStencilView>,

    // Cached viewport
    viewport: D3D11_VIEWPORT,
}

struct DirectXRenderPipelines {
    shadow_pipeline: PipelineState<Shadow>,
    quad_pipeline: PipelineState<Quad>,
    opaque_quad_pipeline: OpaqueQuadPipeline,
    path_tile_pipeline: PipelineState<PathTile>,
    path_curves: StructuredBuffer<PathCurve>,
    path_paints: StructuredBuffer<PathPaint>,
    underline_pipeline: PipelineState<Underline>,
    mono_sprites: PipelineState<MonochromeSprite>,
    subpixel_sprites: PipelineState<SubpixelSprite>,
    poly_sprites: PipelineState<PolychromeSprite>,
    layer_composite: LayerPipeline,
    layer_blur: LayerPipeline,
}

struct DirectXGlobalElements {
    global_params_buffer: Option<ID3D11Buffer>,
    batch_params_buffer: Option<ID3D11Buffer>,
    sampler: Option<ID3D11SamplerState>,
    /// Offscreen layers' parameters and their clamping sampler (Astryx patch R3).
    layer_params_buffer: Option<ID3D11Buffer>,
    layer_sampler: Option<ID3D11SamplerState>,
}

struct Annotation<'a>(&'a ID3DUserDefinedAnnotation);

impl<'a> Annotation<'a> {
    fn new(annotation: &'a ID3DUserDefinedAnnotation, label: HSTRING) -> Self {
        unsafe { annotation.BeginEvent(&label) };
        Self(annotation)
    }
}

impl Drop for Annotation<'_> {
    fn drop(&mut self) {
        unsafe { self.0.EndEvent() };
    }
}

struct DirectComposition {
    comp_device: IDCompositionDevice,
    comp_target: IDCompositionTarget,
    comp_visual: IDCompositionVisual,
}

impl DirectXRendererDevices {
    pub(crate) fn new(
        directx_devices: &DirectXDevices,
        disable_direct_composition: bool,
    ) -> Result<Self> {
        let DirectXDevices {
            adapter,
            dxgi_factory,
            device,
            device_context,
        } = directx_devices;
        let dxgi_device = if disable_direct_composition {
            None
        } else {
            Some(device.cast().context("Creating DXGI device")?)
        };
        let annotation = device_context.cast().ok();
        let device_context1 = device_context.cast().ok();

        Ok(Self {
            adapter: adapter.clone(),
            dxgi_factory: dxgi_factory.clone(),
            device: device.clone(),
            device_context: device_context.clone(),
            device_context1,
            dxgi_device,
            annotation,
        })
    }
}

impl DirectXRenderer {
    pub(crate) fn new(
        hwnd: HWND,
        directx_devices: &DirectXDevices,
        disable_direct_composition: bool,
    ) -> Result<Self> {
        if disable_direct_composition {
            log::info!("Direct Composition is disabled.");
        }

        let devices = DirectXRendererDevices::new(directx_devices, disable_direct_composition)
            .context("Creating DirectX devices")?;
        let atlas = Arc::new(DirectXAtlas::new(&devices.device, &devices.device_context));

        let resources = DirectXResources::new(&devices, 1, 1, hwnd, disable_direct_composition)
            .context("Creating DirectX resources")?;
        let globals = DirectXGlobalElements::new(&devices.device)
            .context("Creating DirectX global elements")?;
        let pipelines = DirectXRenderPipelines::new(&devices.device)
            .context("Creating DirectX render pipelines")?;

        let direct_composition = if disable_direct_composition {
            None
        } else {
            let composition = DirectComposition::new(devices.dxgi_device.as_ref().unwrap(), hwnd)
                .context("Creating DirectComposition")?;
            composition
                .set_swap_chain(
                    resources
                        .swap_chain
                        .as_ref()
                        .context("a windowed renderer has a swap chain")?,
                )
                .context("Setting swap chain for DirectComposition")?;
            Some(composition)
        };

        Ok(DirectXRenderer {
            hwnd,
            atlas,
            devices: Some(devices),
            resources: Some(resources),
            globals,
            pipelines,
            direct_composition,
            font_info: Self::get_font_info(),
            width: 1,
            height: 1,
            layer_pool: LayerTexturePool::default(),
            pass_viewport: D3D11_VIEWPORT::default(),
            headless: false,
            skip_draws: false,
        })
    }

    /// A renderer with no window that draws into an offscreen texture, for headless
    /// rendering and screenshots (Astryx patch R26).
    #[cfg(feature = "test-support")]
    pub(crate) fn new_headless(directx_devices: &DirectXDevices) -> Result<Self> {
        let devices = DirectXRendererDevices::new(directx_devices, true)
            .context("Creating DirectX devices")?;
        let atlas = Arc::new(DirectXAtlas::new(&devices.device, &devices.device_context));
        let resources =
            DirectXResources::new_headless(&devices, 1, 1).context("Creating DirectX resources")?;
        let globals = DirectXGlobalElements::new(&devices.device)
            .context("Creating DirectX global elements")?;
        let pipelines = DirectXRenderPipelines::new(&devices.device)
            .context("Creating DirectX render pipelines")?;
        Ok(DirectXRenderer {
            hwnd: HWND::default(),
            atlas,
            devices: Some(devices),
            resources: Some(resources),
            globals,
            pipelines,
            direct_composition: None,
            font_info: Self::get_font_info(),
            width: 1,
            height: 1,
            layer_pool: LayerTexturePool::default(),
            pass_viewport: D3D11_VIEWPORT::default(),
            headless: true,
            skip_draws: false,
        })
    }

    pub(crate) fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.atlas.clone()
    }

    /// Starts a pass into `target`: clears it, binds it with its depth
    /// buffer, and sets the global parameters for its viewport and origin.
    fn pre_draw(
        &mut self,
        target: &PassTarget,
        clear_color: &[f32; 4],
        depth_scale: f32,
        opaque_prepass: bool,
    ) -> Result<()> {
        let device_context = &self
            .devices
            .as_ref()
            .expect("devices missing")
            .device_context;
        update_buffer(
            device_context,
            self.globals.global_params_buffer.as_ref().unwrap(),
            &[GlobalParams {
                gamma_ratios: self.font_info.gamma_ratios,
                viewport_size: [target.viewport.Width, target.viewport.Height],
                grayscale_enhanced_contrast: self.font_info.grayscale_enhanced_contrast,
                subpixel_enhanced_contrast: self.font_info.subpixel_enhanced_contrast,
                is_bgr: self.font_info.is_bgr as u32,
                depth_scale,
                origin: target.origin,
                opaque_prepass: opaque_prepass as u32,
                _pad: [0; 3],
            }],
        )?;
        self.pass_viewport = target.viewport;
        unsafe {
            device_context.ClearRenderTargetView(
                target
                    .render_target_view
                    .as_ref()
                    .context("missing render target view")?,
                clear_color,
            );
            device_context.ClearDepthStencilView(
                target
                    .depth_stencil_view
                    .as_ref()
                    .context("missing depth stencil view")?,
                D3D11_CLEAR_DEPTH.0,
                0.0,
                0,
            );
            device_context.OMSetRenderTargets(
                Some(slice::from_ref(&target.render_target_view)),
                target.depth_stencil_view.as_ref(),
            );
            device_context.RSSetViewports(Some(slice::from_ref(&target.viewport)));
            device_context
                .VSSetConstantBuffers(0, Some(slice::from_ref(&self.globals.global_params_buffer)));
            device_context
                .VSSetConstantBuffers(1, Some(slice::from_ref(&self.globals.batch_params_buffer)));
            device_context
                .PSSetConstantBuffers(0, Some(slice::from_ref(&self.globals.global_params_buffer)));
        }
        Ok(())
    }

    fn discard_depth_buffer(
        &self,
        depth_stencil_view: Option<&ID3D11DepthStencilView>,
    ) -> Option<()> {
        let context1 = self.devices.as_ref()?.device_context1.as_ref()?;
        unsafe { context1.DiscardView(depth_stencil_view?) };
        Some(())
    }

    #[inline]
    fn present(&mut self) -> Result<()> {
        // A headless renderer has nothing to present (Astryx patch R26).
        let Some(swap_chain) = self
            .resources
            .as_ref()
            .expect("resources missing")
            .swap_chain
            .as_ref()
        else {
            return Ok(());
        };
        let result = unsafe { swap_chain.Present(0, DXGI_PRESENT(0)) };
        result.ok().context("Presenting swap chain failed")
    }

    pub(crate) fn handle_device_lost(&mut self, directx_devices: &DirectXDevices) -> Result<()> {
        try_to_recover_from_device_lost(|| {
            self.handle_device_lost_impl(directx_devices)
                .context("DirectXRenderer handling device lost")
        })
    }

    fn handle_device_lost_impl(&mut self, directx_devices: &DirectXDevices) -> Result<()> {
        let disable_direct_composition = self.direct_composition.is_none();

        unsafe {
            #[cfg(debug_assertions)]
            if let Some(devices) = &self.devices {
                report_live_objects(&devices.device)
                    .context("Failed to report live objects after device lost")
                    .log_err();
            }

            self.resources.take();
            // The layers' textures belong to the lost device.
            self.layer_pool.clear();
            if let Some(devices) = &self.devices {
                devices.device_context.OMSetRenderTargets(None, None);
                devices.device_context.ClearState();
                devices.device_context.Flush();
                #[cfg(debug_assertions)]
                report_live_objects(&devices.device)
                    .context("Failed to report live objects after device lost")
                    .log_err();
            }

            self.direct_composition.take();
            self.devices.take();
        }

        let devices = DirectXRendererDevices::new(directx_devices, disable_direct_composition)
            .context("Recreating DirectX devices")?;
        let resources = if self.headless {
            DirectXResources::new_headless(&devices, self.width, self.height)
        } else {
            DirectXResources::new(
                &devices,
                self.width,
                self.height,
                self.hwnd,
                disable_direct_composition,
            )
        }
        .context("Creating DirectX resources")?;
        let globals = DirectXGlobalElements::new(&devices.device)
            .context("Creating DirectXGlobalElements")?;
        let pipelines = DirectXRenderPipelines::new(&devices.device)
            .context("Creating DirectXRenderPipelines")?;

        let direct_composition = if disable_direct_composition {
            None
        } else {
            let composition =
                DirectComposition::new(devices.dxgi_device.as_ref().unwrap(), self.hwnd)?;
            composition.set_swap_chain(
                resources
                    .swap_chain
                    .as_ref()
                    .context("a windowed renderer has a swap chain")?,
            )?;
            Some(composition)
        };

        self.atlas
            .handle_device_lost(&devices.device, &devices.device_context);

        unsafe {
            devices.device_context.OMSetRenderTargets(
                Some(slice::from_ref(&resources.render_target_view)),
                resources.depth_stencil_view.as_ref(),
            );
        }
        self.devices = Some(devices);
        self.resources = Some(resources);
        self.globals = globals;
        self.pipelines = pipelines;
        self.direct_composition = direct_composition;
        self.skip_draws = true;
        Ok(())
    }

    pub(crate) fn draw(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<()> {
        if self.skip_draws {
            // skip drawing this frame, we just recovered from a device lost event
            // and so likely do not have the textures anymore that are required for drawing
            return Ok(());
        }
        self.render(scene, background_appearance)?;
        self.present()
    }

    /// Clear the render target for `background_appearance` and encode every
    /// primitive batch of `scene` into it, without presenting. Shared by
    /// [`draw`](Self::draw) (which then presents) and
    /// [`render_to_image`](Self::render_to_image) (which reads the target back
    /// instead), so the two cannot drift.
    fn render(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<()> {
        self.layer_pool.begin_frame();
        // Offscreen layers first, so the scene can composite them.
        let layers = self.render_layers(scene)?;
        let resources = self.resources.as_ref().context("resources missing")?;
        let target = PassTarget {
            render_target_view: resources.render_target_view.clone(),
            depth_stencil_view: resources.depth_stencil_view.clone(),
            viewport: resources.viewport,
            origin: [0.0, 0.0],
        };
        let clear_color = match background_appearance {
            WindowBackgroundAppearance::Opaque => [1.0f32; 4],
            _ => [0.0f32; 4],
        };
        let result = self.draw_pass(scene, &target, &clear_color, &layers);
        self.release_layers(layers);
        self.layer_pool.end_frame();
        result
    }

    /// Draws `scene` into `target`, compositing its offscreen layers from
    /// `layers` (indexed like `scene.offscreen_layers`).
    fn draw_pass(
        &mut self,
        scene: &Scene,
        target: &PassTarget,
        clear_color: &[f32; 4],
        layers: &[Option<RenderedLayer>],
    ) -> Result<()> {
        let depth_scale = quad_depth_scale(scene.quads.len());
        // A backdrop blur copies what is drawn before it, so opaque rectangles in front of
        // it can't be drawn ahead (Astryx patch R2).
        let opaque_prepass = scene.backdrop_blurs.is_empty();
        self.pre_draw(target, clear_color, depth_scale, opaque_prepass)?;
        self.upload_scene_buffers(scene)?;

        let annotation = self
            .devices
            .as_ref()
            .and_then(|devices| devices.annotation.clone())
            .filter(|annotation| unsafe { annotation.GetStatus().as_bool() });

        if opaque_prepass && !scene.quads.is_empty() {
            let _annotation = annotation.as_ref().map(|annotation| {
                Annotation::new(
                    annotation,
                    HSTRING::from(format!("opaque quads ({})", scene.quads.len())),
                )
            });
            self.draw_opaque_quads(scene.quads.len())?;
        }

        let mut quad_cursor: u32 = 0;
        let mut path_tile_cursor = 0;
        for batch in scene.batches_with_layers() {
            let _annotation = annotation
                .as_ref()
                .map(|annotation| Annotation::new(annotation, HSTRING::from(batch.label())));

            // Quad shaders assign each quad its own depth.
            // In every other batch type, the depth is fixed to the position of the quad cursor.
            if matches!(&batch, SceneBatch::Primitives(PrimitiveBatch::Quads(_))) {
                self.set_viewport_depth_range(0.0, 1.0)?;
            } else {
                let depth = quad_depth(quad_cursor, depth_scale);
                self.set_viewport_depth_range(depth, depth)?;
            }

            let batch = match batch {
                SceneBatch::Primitives(batch) => batch,
                SceneBatch::Layers(range) => {
                    for composite in &scene.layer_composites[range] {
                        let index = composite.layer as usize;
                        if let (Some(layer), Some(Some(rendered))) =
                            (scene.offscreen_layers.get(index), layers.get(index))
                        {
                            self.draw_layer_composite(composite, layer, rendered)?;
                        }
                    }
                    continue;
                }
                SceneBatch::BackdropBlurs(range) => {
                    for blur in &scene.backdrop_blurs[range] {
                        self.draw_backdrop_blur(
                            blur,
                            target,
                            quad_depth(quad_cursor, depth_scale),
                        )?;
                    }
                    continue;
                }
            };

            match batch {
                PrimitiveBatch::Shadows(range) => self.draw_shadows(range.start, range.len()),
                PrimitiveBatch::Quads(range) => {
                    quad_cursor += range.len() as u32;
                    self.draw_quads(range.start, range.len())
                }
                PrimitiveBatch::Paths(range) => {
                    let tiles_start = path_tile_cursor;
                    path_tile_cursor += scene.paths[range]
                        .iter()
                        .map(PaintedPath::tile_count)
                        .sum::<usize>();
                    self.draw_paths(tiles_start..path_tile_cursor)
                }
                PrimitiveBatch::Underlines(range) => self.draw_underlines(range.start, range.len()),
                PrimitiveBatch::MonochromeSprites { texture_id, range } => {
                    self.draw_monochrome_sprites(texture_id, range.start, range.len())
                }
                PrimitiveBatch::SubpixelSprites { texture_id, range } => {
                    self.draw_subpixel_sprites(texture_id, range.start, range.len())
                }
                PrimitiveBatch::PolychromeSprites { texture_id, range } => {
                    self.draw_polychrome_sprites(texture_id, range.start, range.len())
                }
                PrimitiveBatch::Surfaces(range) => self.draw_surfaces(&scene.surfaces[range]),
                // Native views are only composited on macOS.
                PrimitiveBatch::NativeViews(_) => Ok(()),
            }
            .with_context(|| {
                format!(
                    "scene too large:\
                    {} paths, {} shadows, {} quads, {} underlines, {} mono, {} subpixel, {} poly, {} surfaces",
                    scene.paths.len(),
                    scene.shadows.len(),
                    scene.quads.len(),
                    scene.underlines.len(),
                    scene.monochrome_sprites.len(),
                    scene.subpixel_sprites.len(),
                    scene.polychrome_sprites.len(),
                    scene.surfaces.len(),
                )
            })?;
        }
        self.discard_depth_buffer(target.depth_stencil_view.as_ref());
        Ok(())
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
            || width as u32 > MAX_LAYER_SIZE
            || height as u32 > MAX_LAYER_SIZE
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
        if layer.filter.blur > 0.0 {
            if let Err(error) =
                self.blur_layer(&rendered.color, layer.filter.blur, false, width, height)
            {
                self.release_layers(vec![Some(rendered)]);
                return Err(error);
            }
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
        let devices = self.devices.as_ref().context("devices missing")?;
        let texture = match self.layer_pool.acquire(&devices.device, width, height) {
            Ok(texture) => texture,
            Err(error) => {
                self.release_layers(children);
                return Err(error);
            }
        };
        let target = PassTarget {
            render_target_view: texture.render_target_view.clone(),
            depth_stencil_view: texture.depth_stencil_view.clone(),
            viewport: D3D11_VIEWPORT {
                TopLeftX: 0.0,
                TopLeftY: 0.0,
                Width: width as f32,
                Height: height as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            },
            origin: [
                layer.region.origin.x.0 as f32,
                layer.region.origin.y.0 as f32,
            ],
        };
        let result = self.draw_pass(scene, &target, &[0.0; 4], &children);
        self.release_layers(children);
        match result {
            Ok(()) => Ok(texture),
            Err(error) => {
                self.layer_pool.release(texture);
                Err(error)
            }
        }
    }

    /// Blurs a layer's texture in place: horizontally into a scratch
    /// texture, then vertically back.
    /// `mirror` mirrors the region's pixels beyond its edges, as a backdrop's are (Astryx
    /// patches R2, R35); otherwise the region ends in transparency, as a layer's content does.
    fn blur_layer(
        &mut self,
        texture: &LayerTexture,
        sigma: f32,
        mirror: bool,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let scratch = self.layer_pool.acquire(&devices.device, width, height)?;
        let pass = |direction| BlurPass {
            source_size: [width, height],
            destination_size: [width, height],
            direction,
            sigma,
            mirror,
            scale: 1.0,
            padding: 0.0,
        };
        let first = self.blur_pass(texture, &scratch, &pass([1.0, 0.0]));
        let second = first.and_then(|()| self.blur_pass(&scratch, texture, &pass([0.0, 1.0])));
        self.layer_pool.release(scratch);
        second
    }

    /// One pass of a blur from `source` into `destination`, both from their top-left.
    fn blur_pass(
        &self,
        source: &LayerTexture,
        destination: &LayerTexture,
        pass: &BlurPass,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = &devices.device_context;
        let [width, height] = pass.source_size;
        let params = LayerParams {
            region: [0.0, 0.0, width as f32, height as f32],
            texture_size: [source.width as f32, source.height as f32],
            blur_direction: pass.direction,
            blur_sigma: pass.sigma,
            blur_mirror: if pass.mirror { 1.0 } else { 0.0 },
            blur_scale: pass.scale,
            padding: [pass.padding; 2],
            ..LayerParams::default()
        };
        update_buffer(
            context,
            self.globals
                .layer_params_buffer
                .as_ref()
                .context("layer params buffer missing")?,
            &[params],
        )?;
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: pass.destination_size[0] as f32,
            Height: pass.destination_size[1] as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        unsafe {
            // The source may still be bound as a render target, and the
            // destination as a shader resource.
            context.OMSetRenderTargets(None, None);
            context.PSSetShaderResources(0, Some(&[None]));
            context.ClearRenderTargetView(
                destination
                    .render_target_view
                    .as_ref()
                    .context("missing layer render target view")?,
                &[0.0; 4],
            );
            context
                .OMSetRenderTargets(Some(slice::from_ref(&destination.render_target_view)), None);
            context.RSSetViewports(Some(slice::from_ref(&viewport)));
        }
        self.pipelines
            .layer_blur
            .bind(context, &self.globals, &source.shader_resource_view, None);
        unsafe {
            context.Draw(4, 0);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }

    /// Blurs a backdrop's copy, `width` by `height` pixels from its top-left, as
    /// [`BackdropBlurPlan`] says (Astryx patches R2, R35), and returns the texture to draw
    /// back with the plan. A small blur is exact and in place; a large one halves the copy
    /// (the first halving adding the mirrored border) and blurs the reduced copy. Either
    /// mirrors the pixels beyond the region's edges. The copy is released on failure.
    fn blur_backdrop(
        &mut self,
        copy: LayerTexture,
        width: u32,
        height: u32,
        sigma: f32,
    ) -> Result<(LayerTexture, BackdropBlurPlan)> {
        let plan = BackdropBlurPlan::new(sigma);
        if sigma <= 0.0 {
            return Ok((copy, plan));
        }
        let mut current = copy;
        let mut size = [width, height];
        for level in 1..=plan.halvings {
            let next_size = [
                plan.halved_size(width, level),
                plan.halved_size(height, level),
            ];
            let devices = self.devices.as_ref().context("devices missing")?;
            let next = match self
                .layer_pool
                .acquire(&devices.device, next_size[0], next_size[1])
            {
                Ok(next) => next,
                Err(error) => {
                    self.layer_pool.release(current);
                    return Err(error);
                }
            };
            let halving = BlurPass {
                source_size: size,
                destination_size: next_size,
                direction: [0.0; 2],
                sigma: 0.0,
                mirror: true,
                scale: 2.0,
                padding: if level == 1 { plan.padding as f32 } else { 0.0 },
            };
            let result = self.blur_pass(&current, &next, &halving);
            self.layer_pool.release(current);
            current = next;
            size = next_size;
            if let Err(error) = result {
                self.layer_pool.release(current);
                return Err(error);
            }
        }
        match self.blur_layer(&current, plan.sigma, true, size[0], size[1]) {
            Ok(()) => Ok((current, plan)),
            Err(error) => {
                self.layer_pool.release(current);
                Err(error)
            }
        }
    }

    /// Draws a backdrop filter (Astryx patches R2, R35): copies the region behind it from
    /// the target, blurs the copy (mirroring the region's pixels beyond its edges, so the
    /// edges don't darken) and draws it back at its depth, recolored, clipped to its
    /// corners and content mask and faded with its opacity.
    fn draw_backdrop_blur(
        &mut self,
        blur: &BackdropBlur,
        target: &PassTarget,
        depth: f32,
    ) -> Result<()> {
        let origin = target.origin;
        let viewport = target.viewport;
        let x0 = (blur.bounds.origin.x.0 - origin[0]).floor().max(0.0);
        let y0 = (blur.bounds.origin.y.0 - origin[1]).floor().max(0.0);
        let x1 = (blur.bounds.origin.x.0 + blur.bounds.size.width.0 - origin[0])
            .ceil()
            .min(viewport.Width);
        let y1 = (blur.bounds.origin.y.0 + blur.bounds.size.height.0 - origin[1])
            .ceil()
            .min(viewport.Height);
        if x1 - x0 < 1.0 || y1 - y0 < 1.0 || blur.is_identity() || blur.opacity <= 0.0 {
            return Ok(());
        }
        let (width, height) = ((x1 - x0) as u32, (y1 - y0) as u32);
        let devices = self.devices.as_ref().context("devices missing")?;
        let device = devices.device.clone();
        let context = devices.device_context.clone();
        let source: ID3D11Resource = unsafe {
            target
                .render_target_view
                .as_ref()
                .context("missing render target view")?
                .GetResource()?
        };
        let copy = self.layer_pool.acquire(&device, width, height)?;
        let region = D3D11_BOX {
            left: x0 as u32,
            top: y0 as u32,
            front: 0,
            right: x1 as u32,
            bottom: y1 as u32,
            back: 1,
        };
        unsafe {
            // The target is read, so it can't stay bound for output meanwhile.
            context.OMSetRenderTargets(None, None);
            context.CopySubresourceRegion(&copy.texture, 0, 0, 0, 0, &source, 0, Some(&region));
        }
        let (blurred, plan) = self.blur_backdrop(copy, width, height, blur.sigma)?;
        let region = [x0 + origin[0], y0 + origin[1], width as f32, height as f32];
        let result = self.composite_backdrop(blur, &blurred, plan, region, target, depth);
        self.layer_pool.release(blurred);
        result
    }

    /// Draws a blurred backdrop back over `region` (in the content's device pixels) at its
    /// depth: a reduced copy is read at the region's pixels scaled down, past its border,
    /// with linear filtering (Astryx patches R2, R35).
    fn composite_backdrop(
        &self,
        blur: &BackdropBlur,
        blurred: &LayerTexture,
        plan: BackdropBlurPlan,
        region: [f32; 4],
        target: &PassTarget,
        depth: f32,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = &devices.device_context;
        unsafe {
            context.OMSetRenderTargets(
                Some(slice::from_ref(&target.render_target_view)),
                target.depth_stencil_view.as_ref(),
            );
        }
        self.set_viewport_depth_range(depth, depth)?;
        let clip = blur.content_mask.bounds;
        let radii = blur.corner_radii;
        let scale = plan.scale() as f32;
        let params = LayerParams {
            region,
            texture_size: [blurred.width as f32 * scale, blurred.height as f32 * scale],
            padding: [plan.padding as f32; 2],
            opacity: blur.opacity,
            brightness: blur.brightness,
            contrast: blur.contrast,
            saturation: blur.saturation,
            clip: [
                clip.origin.x.0,
                clip.origin.y.0,
                clip.size.width.0,
                clip.size.height.0,
            ],
            corner_radii: [
                radii.top_left.0,
                radii.top_right.0,
                radii.bottom_right.0,
                radii.bottom_left.0,
            ],
            rounded_bounds: [
                blur.bounds.origin.x.0,
                blur.bounds.origin.y.0,
                blur.bounds.size.width.0,
                blur.bounds.size.height.0,
            ],
            mask_gradient: [
                blur.mask_gradient[0],
                blur.mask_gradient[1],
                blur.mask_gradient[2],
                0.0,
            ],
            mask_stops: pair_mask_stops(&blur.mask_stops),
            mask_stop_count: blur.mask_stop_count,
            ..LayerParams::default()
        };
        update_buffer(
            context,
            self.globals
                .layer_params_buffer
                .as_ref()
                .context("layer params buffer missing")?,
            &[params],
        )?;
        self.pipelines.layer_composite.bind(
            context,
            &self.globals,
            &blurred.shader_resource_view,
            None,
        );
        unsafe {
            context.Draw(4, 0);
            context.PSSetShaderResources(0, Some(&[None]));
        }
        Ok(())
    }

    fn draw_layer_composite(
        &self,
        composite: &LayerComposite,
        layer: &OffscreenLayer,
        rendered: &RenderedLayer,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let context = &devices.device_context;
        let params =
            LayerParams::for_composite(composite, layer, &rendered.color, rendered.mask.as_ref());
        update_buffer(
            context,
            self.globals
                .layer_params_buffer
                .as_ref()
                .context("layer params buffer missing")?,
            &[params],
        )?;
        self.pipelines.layer_composite.bind(
            context,
            &self.globals,
            &rendered.color.shader_resource_view,
            rendered
                .mask
                .as_ref()
                .map(|mask| &mask.shader_resource_view),
        );
        unsafe {
            context.Draw(4, 0);
            // Unbound, so the textures can be render targets again.
            context.PSSetShaderResources(0, Some(&[None]));
            context.PSSetShaderResources(5, Some(&[None]));
        }
        Ok(())
    }

    fn release_layers(&mut self, layers: Vec<Option<RenderedLayer>>) {
        for layer in layers.into_iter().flatten() {
            self.layer_pool.release(layer.color);
            if let Some(mask) = layer.mask {
                self.layer_pool.release(mask);
            }
        }
    }

    /// Render `scene` to an offscreen CPU image **without presenting** so
    /// the window need never be shown or visible (the macOS headless path
    /// goes through MetalRenderer; this is the Windows analogue). Draws into
    /// the existing render target, copies it into a `D3D11_USAGE_STAGING`
    /// texture, maps it, and converts BGRA to RGBA.
    #[cfg(feature = "test-support")]
    pub(crate) fn render_to_image(
        &mut self,
        scene: &Scene,
        background_appearance: WindowBackgroundAppearance,
    ) -> Result<image::RgbaImage> {
        // A pending device-lost recovery (`skip_draws`) leaves the atlas holding
        // tile references from the previous device; drawing before the forced
        // re-render rebuilds them panics in `DirectXAtlasTextures::texture`.
        anyhow::ensure!(
            !self.skip_draws,
            "render_to_image unavailable while recovering from a lost device"
        );
        self.render(scene, background_appearance)?;

        let devices = self.devices.as_ref().context("devices missing")?;
        let device = &devices.device;
        let context = &devices.device_context;
        let resources = self.resources.as_ref().context("resources missing")?;
        let render_target = resources
            .render_target
            .as_ref()
            .context("render target missing")?;

        // A CPU-readable copy of the render target.
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { render_target.GetDesc(&mut desc) };
        let width = desc.Width;
        let height = desc.Height;
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            MipLevels: 1,
            ArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..desc
        };
        let mut staging: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging))? };
        let staging = staging.context("creating staging texture")?;
        unsafe { context.CopyResource(&staging, render_target) };

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))? };
        let row_bytes = (width as usize) * 4;
        let mut pixels = vec![0u8; row_bytes * height as usize];
        // SAFETY: `Map` succeeded, so `pData` points at `RowPitch * height`
        // readable bytes for as long as the mapping is held, and `RowPitch >=
        // row_bytes` (it only ever adds trailing padding). `pixels` is sized
        // `row_bytes * height`, so every copy stays in bounds on both sides,
        // and the regions cannot overlap (`pixels` is a fresh allocation).
        unsafe {
            let src = mapped.pData as *const u8;
            for row in 0..height as usize {
                let s = src.add(row * mapped.RowPitch as usize);
                let d = pixels.as_mut_ptr().add(row * row_bytes);
                std::ptr::copy_nonoverlapping(s, d, row_bytes);
            }
            context.Unmap(&staging, 0);
        }
        // The render target is BGRA; image::RgbaImage expects RGBA.
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        image::RgbaImage::from_raw(width, height, pixels)
            .context("Failed to build RgbaImage from staging readback")
    }

    fn set_viewport_depth_range(&self, minimum_depth: f32, maximum_depth: f32) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        // Equal endpoints collapse every shader depth to the same value.
        let viewport = D3D11_VIEWPORT {
            MinDepth: minimum_depth,
            MaxDepth: maximum_depth,
            ..self.pass_viewport
        };
        unsafe {
            devices
                .device_context
                .RSSetViewports(Some(slice::from_ref(&viewport)))
        };
        Ok(())
    }

    fn draw_opaque_quads(&self, quad_count: usize) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.opaque_quad_pipeline.draw(
            &devices.device_context,
            &self.pipelines.quad_pipeline,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            quad_count as u32,
        )
    }

    pub(crate) fn resize(&mut self, new_size: Size<DevicePixels>) -> Result<()> {
        let width = new_size.width.0.max(1) as u32;
        let height = new_size.height.0.max(1) as u32;
        if self.width == width && self.height == height {
            return Ok(());
        }
        self.width = width;
        self.height = height;

        // Clear the render target before resizing
        let devices = self.devices.as_ref().context("devices missing")?;
        unsafe { devices.device_context.OMSetRenderTargets(None, None) };
        let resources = self.resources.as_mut().context("resources missing")?;
        resources.render_target.take();
        resources.render_target_view.take();

        // Resizing the swap chain requires a call to the underlying DXGI adapter, which can return the device removed error.
        // The app might have moved to a monitor that's attached to a different graphics device.
        // When a graphics device is removed or reset, the desktop resolution often changes, resulting in a window size change.
        // But here we just return the error, because we are handling device lost scenarios elsewhere.
        if let Some(swap_chain) = resources.swap_chain.as_ref() {
            unsafe {
                swap_chain
                    .ResizeBuffers(
                        BUFFER_COUNT as u32,
                        width,
                        height,
                        RENDER_TARGET_FORMAT,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                    .context("Failed to resize swap chain")?;
            }
        }

        resources.recreate_resources(devices, width, height)?;

        unsafe {
            devices.device_context.OMSetRenderTargets(
                Some(slice::from_ref(&resources.render_target_view)),
                resources.depth_stencil_view.as_ref(),
            );
        }

        Ok(())
    }

    fn upload_scene_buffers(&mut self, scene: &Scene) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;

        if !scene.shadows.is_empty() {
            self.pipelines.shadow_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.shadows,
            )?;
        }

        if !scene.quads.is_empty() {
            self.pipelines.quad_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.quads,
            )?;
        }

        if !scene.paths.is_empty() {
            let mut paints = Vec::with_capacity(scene.paths.len());
            let mut curves = Vec::new();
            let mut tiles = Vec::new();
            for path in &scene.paths {
                path.append_to(&mut paints, &mut curves, &mut tiles);
            }

            self.pipelines.path_tile_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &tiles,
            )?;
            self.pipelines
                .path_curves
                .write(&devices.device, &devices.device_context, &curves)?;
            self.pipelines
                .path_paints
                .write(&devices.device, &devices.device_context, &paints)?;
            let buffers = [
                self.pipelines.path_curves.view.clone(),
                self.pipelines.path_paints.view.clone(),
            ];
            unsafe {
                devices
                    .device_context
                    .VSSetShaderResources(2, Some(&buffers));
                devices
                    .device_context
                    .PSSetShaderResources(2, Some(&buffers));
            }
        }

        if !scene.underlines.is_empty() {
            self.pipelines.underline_pipeline.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.underlines,
            )?;
        }

        if !scene.monochrome_sprites.is_empty() {
            self.pipelines.mono_sprites.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.monochrome_sprites,
            )?;
        }

        if !scene.subpixel_sprites.is_empty() {
            self.pipelines.subpixel_sprites.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.subpixel_sprites,
            )?;
        }

        if !scene.polychrome_sprites.is_empty() {
            self.pipelines.poly_sprites.update_buffer(
                &devices.device,
                &devices.device_context,
                &scene.polychrome_sprites,
            )?;
        }

        Ok(())
    }

    fn draw_shadows(&mut self, start: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.shadow_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            start as u32,
            len as u32,
        )
    }

    fn draw_quads(&mut self, start: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.quad_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            start as u32,
            len as u32,
        )
    }

    fn draw_paths(&mut self, tile_range: Range<usize>) -> Result<()> {
        if tile_range.is_empty() {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.path_tile_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            tile_range.start as u32,
            tile_range.len() as u32,
        )
    }

    fn draw_underlines(&mut self, start: usize, len: usize) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        self.pipelines.underline_pipeline.draw_range(
            &devices.device_context,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            start as u32,
            len as u32,
        )
    }

    fn draw_monochrome_sprites(
        &mut self,
        texture_id: AtlasTextureId,
        start: usize,
        len: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let Some(texture_view) = self.atlas.get_texture_view(texture_id) else {
            return Ok(());
        };
        self.pipelines.mono_sprites.draw_range_with_texture(
            &devices.device_context,
            &texture_view,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            start as u32,
            len as u32,
        )
    }

    fn draw_subpixel_sprites(
        &mut self,
        texture_id: AtlasTextureId,
        start: usize,
        len: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let Some(texture_view) = self.atlas.get_texture_view(texture_id) else {
            return Ok(());
        };
        self.pipelines.subpixel_sprites.draw_range_with_texture(
            &devices.device_context,
            &texture_view,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            start as u32,
            len as u32,
        )
    }

    fn draw_polychrome_sprites(
        &mut self,
        texture_id: AtlasTextureId,
        start: usize,
        len: usize,
    ) -> Result<()> {
        if len == 0 {
            return Ok(());
        }
        let devices = self.devices.as_ref().context("devices missing")?;
        let Some(texture_view) = self.atlas.get_texture_view(texture_id) else {
            return Ok(());
        };
        self.pipelines.poly_sprites.draw_range_with_texture(
            &devices.device_context,
            &texture_view,
            self.globals
                .batch_params_buffer
                .as_ref()
                .context("batch params buffer missing")?,
            slice::from_ref(&self.globals.sampler),
            start as u32,
            len as u32,
        )
    }

    fn draw_surfaces(&mut self, surfaces: &[PaintSurface]) -> Result<()> {
        if surfaces.is_empty() {
            return Ok(());
        }
        Ok(())
    }

    pub(crate) fn gpu_specs(&self) -> Result<GpuSpecs> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let desc = unsafe { devices.adapter.GetDesc1() }?;
        let is_software_emulated = (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0;
        let device_name = String::from_utf16_lossy(&desc.Description)
            .trim_matches(char::from(0))
            .to_string();
        let driver_name = match desc.VendorId {
            0x10DE => "NVIDIA Corporation".to_string(),
            0x1002 => "AMD Corporation".to_string(),
            0x8086 => "Intel Corporation".to_string(),
            id => format!("Unknown Vendor (ID: {:#X})", id),
        };
        let driver_version = unsafe { devices.adapter.CheckInterfaceSupport(&IDXGIDevice::IID) }
            .map(|version| {
                format!(
                    "{}.{}.{}.{}",
                    version >> 48,
                    (version >> 32) & 0xFFFF,
                    (version >> 16) & 0xFFFF,
                    version & 0xFFFF
                )
            })
            .context("Failed to get gpu driver info")
            .log_err()
            .unwrap_or("Unknown Driver".to_string());
        Ok(GpuSpecs {
            is_software_emulated,
            device_name,
            driver_name,
            driver_info: driver_version,
        })
    }

    pub(crate) fn get_font_info() -> &'static FontInfo {
        static CACHED_FONT_INFO: OnceLock<FontInfo> = OnceLock::new();
        CACHED_FONT_INFO.get_or_init(|| unsafe {
            let factory: IDWriteFactory5 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).unwrap();
            let render_params: IDWriteRenderingParams1 =
                factory.CreateRenderingParams().unwrap().cast().unwrap();
            FontInfo {
                gamma_ratios: gpui::get_gamma_correction_ratios(render_params.GetGamma()),
                grayscale_enhanced_contrast: render_params.GetGrayscaleEnhancedContrast(),
                subpixel_enhanced_contrast: render_params.GetEnhancedContrast(),
                is_bgr: render_params.GetPixelGeometry() == DWRITE_PIXEL_GEOMETRY_BGR,
            }
        })
    }

    pub(crate) fn mark_drawable(&mut self) {
        self.skip_draws = false;
    }
}

impl DirectXResources {
    pub fn new(
        devices: &DirectXRendererDevices,
        width: u32,
        height: u32,
        hwnd: HWND,
        disable_direct_composition: bool,
    ) -> Result<Self> {
        let swap_chain = if disable_direct_composition {
            create_swap_chain(&devices.dxgi_factory, &devices.device, hwnd, width, height)?
        } else {
            create_swap_chain_for_composition(
                &devices.dxgi_factory,
                &devices.device,
                width,
                height,
            )?
        };

        let (
            render_target,
            render_target_view,
            depth_stencil_texture,
            depth_stencil_view,
            viewport,
        ) = create_resources(devices, Some(&swap_chain), width, height)?;
        set_rasterizer_state(&devices.device, &devices.device_context)?;

        Ok(Self {
            swap_chain: Some(swap_chain),
            render_target: Some(render_target),
            render_target_view,
            depth_stencil_texture,
            depth_stencil_view,
            viewport,
        })
    }

    /// Resources that draw into an offscreen texture, with no swap chain (Astryx patch
    /// R26).
    pub fn new_headless(devices: &DirectXRendererDevices, width: u32, height: u32) -> Result<Self> {
        let (
            render_target,
            render_target_view,
            depth_stencil_texture,
            depth_stencil_view,
            viewport,
        ) = create_resources(devices, None, width, height)?;
        set_rasterizer_state(&devices.device, &devices.device_context)?;
        Ok(Self {
            swap_chain: None,
            render_target: Some(render_target),
            render_target_view,
            depth_stencil_texture,
            depth_stencil_view,
            viewport,
        })
    }

    #[inline]
    fn recreate_resources(
        &mut self,
        devices: &DirectXRendererDevices,
        width: u32,
        height: u32,
    ) -> Result<()> {
        let (
            render_target,
            render_target_view,
            depth_stencil_texture,
            depth_stencil_view,
            viewport,
        ) = create_resources(devices, self.swap_chain.as_ref(), width, height)?;
        self.render_target = Some(render_target);
        self.render_target_view = render_target_view;
        self.depth_stencil_texture = depth_stencil_texture;
        self.depth_stencil_view = depth_stencil_view;
        self.viewport = viewport;
        Ok(())
    }
}

impl DirectXRenderPipelines {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let shadow_pipeline = PipelineState::new(
            device,
            "shadow_pipeline",
            ShaderModule::Shadow,
            4,
            create_blend_state(device)?,
        )?;
        let quad_pipeline = PipelineState::new(
            device,
            "quad_pipeline",
            ShaderModule::Quad,
            64,
            create_blend_state(device)?,
        )?;
        let path_tile_pipeline = PipelineState::new(
            device,
            "path_tile_pipeline",
            ShaderModule::PathTile,
            64,
            create_blend_state(device)?,
        )?;
        let path_curves = StructuredBuffer::new(device, "path_curves", 256)?;
        let path_paints = StructuredBuffer::new(device, "path_paints", 64)?;
        let underline_pipeline = PipelineState::new(
            device,
            "underline_pipeline",
            ShaderModule::Underline,
            4,
            create_blend_state(device)?,
        )?;
        let mono_sprites = PipelineState::new(
            device,
            "monochrome_sprite_pipeline",
            ShaderModule::MonochromeSprite,
            512,
            create_blend_state(device)?,
        )?;
        let subpixel_sprites = PipelineState::new(
            device,
            "subpixel_sprite_pipeline",
            ShaderModule::SubpixelSprite,
            512,
            create_blend_state_for_subpixel_rendering(device)?,
        )?;
        let poly_sprites = PipelineState::new(
            device,
            "polychrome_sprite_pipeline",
            ShaderModule::PolychromeSprite,
            16,
            create_blend_state(device)?,
        )?;
        let opaque_quad_pipeline = OpaqueQuadPipeline::new(device)?;
        let layer_composite = LayerPipeline::new(
            device,
            ShaderModule::LayerComposite,
            create_premultiplied_blend_state(device)?,
            create_depth_stencil_state(device, D3D11_DEPTH_WRITE_MASK_ZERO)?,
        )?;
        let layer_blur = LayerPipeline::new(
            device,
            ShaderModule::LayerBlur,
            create_opaque_blend_state(device)?,
            create_disabled_depth_stencil_state(device)?,
        )?;

        Ok(Self {
            shadow_pipeline,
            quad_pipeline,
            opaque_quad_pipeline,
            path_tile_pipeline,
            path_curves,
            path_paints,
            underline_pipeline,
            mono_sprites,
            subpixel_sprites,
            poly_sprites,
            layer_composite,
            layer_blur,
        })
    }
}

impl DirectComposition {
    pub fn new(dxgi_device: &IDXGIDevice, hwnd: HWND) -> Result<Self> {
        let comp_device = get_comp_device(dxgi_device)?;
        let comp_target = unsafe { comp_device.CreateTargetForHwnd(hwnd, false) }?;
        let comp_visual = unsafe { comp_device.CreateVisual() }?;

        Ok(Self {
            comp_device,
            comp_target,
            comp_visual,
        })
    }

    pub fn set_swap_chain(&self, swap_chain: &IDXGISwapChain1) -> Result<()> {
        unsafe {
            self.comp_visual.SetContent(swap_chain)?;
            self.comp_target.SetRoot(&self.comp_visual)?;
            self.comp_device.Commit()?;
        }
        Ok(())
    }
}

impl DirectXGlobalElements {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let global_params_buffer = create_constant_buffer::<GlobalParams>(device)?;
        let batch_params_buffer = create_constant_buffer::<BatchParams>(device)?;
        let layer_params_buffer = create_constant_buffer::<LayerParams>(device)?;
        // Clamped, so a layer's edge never samples the opposite edge.
        let layer_sampler = unsafe {
            let desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_ALWAYS,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: D3D11_FLOAT32_MAX,
            };
            let mut output = None;
            device.CreateSamplerState(&desc, Some(&mut output))?;
            output
        };

        let sampler = unsafe {
            let desc = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MipLODBias: 0.0,
                MaxAnisotropy: 1,
                ComparisonFunc: D3D11_COMPARISON_ALWAYS,
                BorderColor: [0.0; 4],
                MinLOD: 0.0,
                MaxLOD: D3D11_FLOAT32_MAX,
            };
            let mut output = None;
            device.CreateSamplerState(&desc, Some(&mut output))?;
            output
        };

        Ok(Self {
            global_params_buffer,
            batch_params_buffer,
            sampler,
            layer_params_buffer,
            layer_sampler,
        })
    }
}

#[derive(Debug, Default)]
#[repr(C)]
struct GlobalParams {
    gamma_ratios: [f32; 4],
    viewport_size: [f32; 2],
    grayscale_enhanced_contrast: f32,
    subpixel_enhanced_contrast: f32,
    is_bgr: u32,
    depth_scale: f32,
    /// Where the target's top-left pixel is in the window's device pixels.
    origin: [f32; 2],
    /// Whether opaque rectangles were drawn ahead of the pass, so the quad pass skips
    /// them; not when the pass has a backdrop blur, which must not see what is in front
    /// of it (Astryx patch R2).
    opaque_prepass: u32,
    _pad: [u32; 3],
}

/// The largest side of an offscreen layer's texture (Direct3D 11's limit).
const MAX_LAYER_SIZE: u32 = D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION;

/// What a pass draws into: the window's back buffer or a layer's texture.
struct PassTarget {
    render_target_view: Option<ID3D11RenderTargetView>,
    depth_stencil_view: Option<ID3D11DepthStencilView>,
    viewport: D3D11_VIEWPORT,
    origin: [f32; 2],
}

/// A texture an offscreen layer is drawn into, with its depth buffer.
struct LayerTexture {
    texture: ID3D11Texture2D,
    render_target_view: Option<ID3D11RenderTargetView>,
    shader_resource_view: Option<ID3D11ShaderResourceView>,
    _depth_texture: ID3D11Texture2D,
    depth_stencil_view: Option<ID3D11DepthStencilView>,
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
    fn acquire(&mut self, device: &ID3D11Device, width: u32, height: u32) -> Result<LayerTexture> {
        let round = |size: u32| {
            size.next_multiple_of(LAYER_TEXTURE_GRANULARITY)
                .min(MAX_LAYER_SIZE)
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
            return Ok(self.free.swap_remove(index));
        }
        create_layer_texture(device, rounded_width, rounded_height)
    }

    fn release(&mut self, mut texture: LayerTexture) {
        texture.last_used_frame = self.frame;
        self.free.push(texture);
    }
}

fn create_layer_texture(device: &ID3D11Device, width: u32, height: u32) -> Result<LayerTexture> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: RENDER_TARGET_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    let texture = texture.context("creating a layer texture")?;
    let mut render_target_view = None;
    unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut render_target_view))? };
    let mut shader_resource_view = None;
    unsafe { device.CreateShaderResourceView(&texture, None, Some(&mut shader_resource_view))? };
    let (depth_texture, depth_stencil_view) =
        create_depth_stencil_texture_and_view(device, width, height)?;
    Ok(LayerTexture {
        texture,
        render_target_view,
        shader_resource_view,
        _depth_texture: depth_texture,
        depth_stencil_view,
        width,
        height,
        last_used_frame: 0,
    })
}

/// The `LayerParams` constant buffer of `shaders.hlsl`.
#[derive(Clone, Copy, Debug)]
#[repr(C)]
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
    /// Whether the blur mirrors the region's pixels beyond its edges (a backdrop, Astryx
    /// patches R2, R35) rather than reading transparency there.
    blur_mirror: f32,
    mask_texture_size: [f32; 2],
    /// How far before the region the texture starts, or a blur pass's destination: a
    /// reduced backdrop's mirrored border (Astryx patch R35); zero for none.
    padding: [f32; 2],
    /// The composite's corner radii in device pixels, clockwise from the top left (a
    /// backdrop blur's, Astryx patch R2); zero for none.
    corner_radii: [f32; 4],
    /// The rounded rectangle the radii round: the element's own bounds, which the region
    /// may cut (Astryx patch R2).
    rounded_bounds: [f32; 4],
    /// How many source pixels a blur pass's destination pixel spans: 2 when it halves a
    /// backdrop's copy, else 1 (Astryx patch R35).
    blur_scale: f32,
    /// CSS `saturate()` and `contrast()` on the composite; 1 for none (Astryx patch R35).
    saturation: f32,
    contrast: f32,
    _pad3: f32,
}

/// One pass of a layer's or a backdrop's blur (Astryx patches R3, R35).
#[derive(Clone, Copy, Debug)]
struct BlurPass {
    /// The source region's size, from its texture's top-left.
    source_size: [u32; 2],
    /// The size drawn, from the destination's top-left.
    destination_size: [u32; 2],
    /// The Gaussian's step, (1, 0) or (0, 1).
    direction: [f32; 2],
    /// The Gaussian's standard deviation; zero for a copy, or a halving.
    sigma: f32,
    /// Whether the source's pixels are mirrored beyond its edges, as a backdrop's are.
    mirror: bool,
    /// How many source pixels a destination pixel spans: 2 for a halving.
    scale: f32,
    /// How far before the region the destination starts: the first halving's border.
    padding: f32,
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
            corner_radii: [0.0; 4],
            rounded_bounds: [0.0; 4],
            blur_scale: 1.0,
            saturation: 1.0,
            contrast: 1.0,
            _pad3: 0.0,
        }
    }
}

impl LayerParams {
    fn for_composite(
        composite: &LayerComposite,
        layer: &OffscreenLayer,
        texture: &LayerTexture,
        mask: Option<&LayerTexture>,
    ) -> Self {
        let has_mask = mask.is_some();
        let filter = &layer.filter;
        let [[a, b], [c, d]] = composite.transformation.rotation_scale;
        let mask_stops = pair_mask_stops(&filter.mask_stops);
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
                if has_mask { 1.0 } else { 0.0 },
            ],
            mask_stops,
            mask_texture_size: mask
                .map_or([1.0; 2], |mask| [mask.width as f32, mask.height as f32]),
            ..Self::default()
        }
    }
}

/// A mask's `(parameter, alpha)` stops two to a `float4`, as the shader reads them.
fn pair_mask_stops(stops: &[[f32; 2]; gpui::MAX_LAYER_MASK_STOPS]) -> [[f32; 4]; 4] {
    let mut paired = [[0.0; 4]; 4];
    for (index, stop) in stops.iter().enumerate() {
        let pair = &mut paired[index / 2];
        pair[(index % 2) * 2] = stop[0];
        pair[(index % 2) * 2 + 1] = stop[1];
    }
    paired
}

/// The shaders and fixed state of an offscreen layer pass: compositing or
/// blurring (Astryx patch R3).
struct LayerPipeline {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    blend_state: ID3D11BlendState,
    depth_stencil_state: ID3D11DepthStencilState,
}

impl LayerPipeline {
    fn new(
        device: &ID3D11Device,
        module: ShaderModule,
        blend_state: ID3D11BlendState,
        depth_stencil_state: ID3D11DepthStencilState,
    ) -> Result<Self> {
        let vertex = {
            let raw_shader = RawShaderBytes::new(module, ShaderTarget::Vertex)?;
            create_vertex_shader(device, raw_shader.as_bytes())?
        };
        let fragment = {
            let raw_shader = RawShaderBytes::new(module, ShaderTarget::Fragment)?;
            create_fragment_shader(device, raw_shader.as_bytes())?
        };
        Ok(Self {
            vertex,
            fragment,
            blend_state,
            depth_stencil_state,
        })
    }

    fn bind(
        &self,
        context: &ID3D11DeviceContext,
        globals: &DirectXGlobalElements,
        texture: &Option<ID3D11ShaderResourceView>,
        mask: Option<&Option<ID3D11ShaderResourceView>>,
    ) {
        unsafe {
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.fragment, None);
            context.OMSetBlendState(&self.blend_state, None, 0xFFFFFFFF);
            context.OMSetDepthStencilState(&self.depth_stencil_state, 0);
            context.VSSetConstantBuffers(2, Some(slice::from_ref(&globals.layer_params_buffer)));
            context.PSSetConstantBuffers(2, Some(slice::from_ref(&globals.layer_params_buffer)));
            context.PSSetSamplers(1, Some(slice::from_ref(&globals.layer_sampler)));
            context.PSSetShaderResources(0, Some(slice::from_ref(texture)));
            if let Some(mask) = mask {
                context.PSSetShaderResources(5, Some(slice::from_ref(mask)));
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
#[repr(C, align(16))]
struct BatchParams {
    start_index: u32,
    _padding: [u32; 3],
}

struct StructuredBuffer<T> {
    label: &'static str,
    buffer: ID3D11Buffer,
    capacity: usize,
    view: Option<ID3D11ShaderResourceView>,
    _marker: std::marker::PhantomData<T>,
}

impl<T> StructuredBuffer<T> {
    fn new(device: &ID3D11Device, label: &'static str, capacity: usize) -> Result<Self> {
        let buffer = create_buffer(device, std::mem::size_of::<T>(), capacity)?;
        let view = create_buffer_view(device, &buffer)?;
        Ok(StructuredBuffer {
            label,
            buffer,
            capacity,
            view,
            _marker: std::marker::PhantomData,
        })
    }

    fn write(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        data: &[T],
    ) -> Result<()> {
        self.ensure_capacity(device, data.len())?;
        update_buffer(device_context, &self.buffer, data)
    }

    fn ensure_capacity(&mut self, device: &ID3D11Device, len: usize) -> Result<()> {
        if self.capacity < len {
            let element_size = std::mem::size_of::<T>().max(1);
            let required_size = len.checked_mul(element_size);
            anyhow::ensure!(
                required_size.is_some_and(|size| size <= MAX_INSTANCE_BUFFER_SIZE),
                "{} buffer needs {len} elements of {element_size} bytes, above the maximum of {MAX_INSTANCE_BUFFER_SIZE} bytes",
                self.label
            );
            let new_capacity = len
                .next_power_of_two()
                .min(MAX_INSTANCE_BUFFER_SIZE / element_size);
            log::debug!(
                "Updating {} buffer size from {} to {}",
                self.label,
                self.capacity,
                new_capacity
            );
            let buffer = create_buffer(device, std::mem::size_of::<T>(), new_capacity)?;
            let view = create_buffer_view(device, &buffer)?;
            self.buffer = buffer;
            self.view = view;
            self.capacity = new_capacity;
        }
        Ok(())
    }
}

struct PipelineState<T> {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    instances: StructuredBuffer<T>,
    blend_state: ID3D11BlendState,
    depth_stencil_state: ID3D11DepthStencilState,
}

impl<T> PipelineState<T> {
    fn new(
        device: &ID3D11Device,
        label: &'static str,
        shader_module: ShaderModule,
        buffer_size: usize,
        blend_state: ID3D11BlendState,
    ) -> Result<Self> {
        let vertex = {
            let raw_shader = RawShaderBytes::new(shader_module, ShaderTarget::Vertex)?;
            create_vertex_shader(device, raw_shader.as_bytes())?
        };
        let fragment = {
            let raw_shader = RawShaderBytes::new(shader_module, ShaderTarget::Fragment)?;
            create_fragment_shader(device, raw_shader.as_bytes())?
        };

        Ok(PipelineState {
            vertex,
            fragment,
            instances: StructuredBuffer::new(device, label, buffer_size)?,
            blend_state,
            depth_stencil_state: create_depth_stencil_state(device, D3D11_DEPTH_WRITE_MASK_ZERO)?,
        })
    }

    fn update_buffer(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        data: &[T],
    ) -> Result<()> {
        self.instances.write(device, device_context, data)
    }

    fn draw_range(
        &self,
        device_context: &ID3D11DeviceContext,
        batch_params_buffer: &ID3D11Buffer,
        first_instance: u32,
        instance_count: u32,
    ) -> Result<()> {
        self.ensure_range(first_instance, instance_count)?;
        update_batch_start(device_context, batch_params_buffer, first_instance)?;
        set_pipeline_state(
            device_context,
            slice::from_ref(&self.instances.view),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
            &self.depth_stencil_state,
        );
        unsafe {
            device_context.DrawInstanced(4, instance_count, 0, 0);
        }
        Ok(())
    }

    fn draw_range_with_texture(
        &self,
        device_context: &ID3D11DeviceContext,
        texture: &[Option<ID3D11ShaderResourceView>],
        batch_params_buffer: &ID3D11Buffer,
        sampler: &[Option<ID3D11SamplerState>],
        first_instance: u32,
        instance_count: u32,
    ) -> Result<()> {
        self.ensure_range(first_instance, instance_count)?;
        update_batch_start(device_context, batch_params_buffer, first_instance)?;
        set_pipeline_state(
            device_context,
            slice::from_ref(&self.instances.view),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
            &self.depth_stencil_state,
        );
        unsafe {
            device_context.PSSetSamplers(0, Some(sampler));
            device_context.VSSetShaderResources(0, Some(texture));
            device_context.PSSetShaderResources(0, Some(texture));
            device_context.DrawInstanced(4, instance_count, 0, 0);
            let unbound = [None];
            device_context.VSSetShaderResources(0, Some(&unbound));
            device_context.PSSetShaderResources(0, Some(&unbound));
        }
        Ok(())
    }

    fn ensure_range(&self, first_instance: u32, instance_count: u32) -> Result<()> {
        anyhow::ensure!(
            first_instance as usize + instance_count as usize <= self.instances.capacity,
            "DirectX instance range exceeds the {} buffer",
            self.instances.label
        );
        Ok(())
    }
}

/// Draws opaque rectangles ahead of everything else, writing depth so that
/// later passes skip the pixels they cover.
struct OpaqueQuadPipeline {
    vertex: ID3D11VertexShader,
    fragment: ID3D11PixelShader,
    blend_state: ID3D11BlendState,
    depth_stencil_state: ID3D11DepthStencilState,
}

impl OpaqueQuadPipeline {
    fn new(device: &ID3D11Device) -> Result<Self> {
        let vertex = {
            let raw_shader = RawShaderBytes::new(ShaderModule::OpaqueQuad, ShaderTarget::Vertex)?;
            create_vertex_shader(device, raw_shader.as_bytes())?
        };
        let fragment = {
            let raw_shader = RawShaderBytes::new(ShaderModule::OpaqueQuad, ShaderTarget::Fragment)?;
            create_fragment_shader(device, raw_shader.as_bytes())?
        };
        Ok(OpaqueQuadPipeline {
            vertex,
            fragment,
            blend_state: create_opaque_blend_state(device)?,
            depth_stencil_state: create_depth_stencil_state(device, D3D11_DEPTH_WRITE_MASK_ALL)?,
        })
    }

    /// Draws every quad, last first. The vertex shader drops all but opaque
    /// rectangles.
    fn draw(
        &self,
        device_context: &ID3D11DeviceContext,
        quad_pipeline: &PipelineState<Quad>,
        batch_params_buffer: &ID3D11Buffer,
        quad_count: u32,
    ) -> Result<()> {
        if quad_count == 0 {
            return Ok(());
        }
        quad_pipeline.ensure_range(0, quad_count)?;
        // Drawing front to back lets the depth test skip pixels that a later
        // quad already covers.
        update_batch_start(device_context, batch_params_buffer, quad_count - 1)?;
        set_pipeline_state(
            device_context,
            slice::from_ref(&quad_pipeline.instances.view),
            D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
            &self.vertex,
            &self.fragment,
            &self.blend_state,
            &self.depth_stencil_state,
        );
        unsafe { device_context.DrawInstanced(4, quad_count, 0, 0) };
        Ok(())
    }
}

impl Drop for DirectXRenderer {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        if let Some(devices) = &self.devices {
            report_live_objects(&devices.device).ok();
        }
    }
}

#[inline]
fn get_comp_device(dxgi_device: &IDXGIDevice) -> Result<IDCompositionDevice> {
    Ok(unsafe { DCompositionCreateDevice(dxgi_device)? })
}

fn create_swap_chain_for_composition(
    dxgi_factory: &IDXGIFactory6,
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1> {
    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: RENDER_TARGET_FORMAT,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: BUFFER_COUNT as u32,
        // Composition SwapChains only support the DXGI_SCALING_STRETCH Scaling.
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
        Flags: 0,
    };
    Ok(unsafe { dxgi_factory.CreateSwapChainForComposition(device, &desc, None)? })
}

fn create_swap_chain(
    dxgi_factory: &IDXGIFactory6,
    device: &ID3D11Device,
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1> {
    use windows::Win32::Graphics::Dxgi::DXGI_MWA_NO_ALT_ENTER;

    let desc = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: RENDER_TARGET_FORMAT,
        Stereo: false.into(),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: BUFFER_COUNT as u32,
        Scaling: DXGI_SCALING_NONE,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    };
    let swap_chain =
        unsafe { dxgi_factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None) }?;
    unsafe { dxgi_factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) }?;
    Ok(swap_chain)
}

#[inline]
fn create_resources(
    devices: &DirectXRendererDevices,
    swap_chain: Option<&IDXGISwapChain1>,
    width: u32,
    height: u32,
) -> Result<(
    ID3D11Texture2D,
    Option<ID3D11RenderTargetView>,
    ID3D11Texture2D,
    Option<ID3D11DepthStencilView>,
    D3D11_VIEWPORT,
)> {
    let (render_target, render_target_view) = match swap_chain {
        Some(swap_chain) => create_render_target_and_its_view(swap_chain, &devices.device)?,
        None => create_offscreen_render_target(&devices.device, width, height)?,
    };
    let (depth_stencil_texture, depth_stencil_view) =
        create_depth_stencil_texture_and_view(&devices.device, width, height)?;
    let viewport = set_viewport(&devices.device_context, width as f32, height as f32);
    Ok((
        render_target,
        render_target_view,
        depth_stencil_texture,
        depth_stencil_view,
        viewport,
    ))
}

/// A texture to draw into instead of a swap chain's buffer, in the swap chain's format
/// (Astryx patch R26).
fn create_offscreen_render_target(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, Option<ID3D11RenderTargetView>)> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: RENDER_TARGET_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture))? };
    let texture = texture.context("creating the offscreen render target")?;
    let mut render_target_view = None;
    unsafe { device.CreateRenderTargetView(&texture, None, Some(&mut render_target_view))? };
    Ok((texture, render_target_view))
}

#[inline]
fn create_render_target_and_its_view(
    swap_chain: &IDXGISwapChain1,
    device: &ID3D11Device,
) -> Result<(ID3D11Texture2D, Option<ID3D11RenderTargetView>)> {
    let render_target: ID3D11Texture2D = unsafe { swap_chain.GetBuffer(0) }?;
    let mut render_target_view = None;
    unsafe { device.CreateRenderTargetView(&render_target, None, Some(&mut render_target_view))? };
    Ok((render_target, render_target_view))
}

#[inline]
fn set_viewport(device_context: &ID3D11DeviceContext, width: f32, height: f32) -> D3D11_VIEWPORT {
    let viewport = [D3D11_VIEWPORT {
        TopLeftX: 0.0,
        TopLeftY: 0.0,
        Width: width,
        Height: height,
        MinDepth: 0.0,
        MaxDepth: 1.0,
    }];
    unsafe { device_context.RSSetViewports(Some(&viewport)) };
    viewport[0]
}

#[inline]
fn create_depth_stencil_texture_and_view(
    device: &ID3D11Device,
    width: u32,
    height: u32,
) -> Result<(ID3D11Texture2D, Option<ID3D11DepthStencilView>)> {
    let texture = unsafe {
        let mut output = None;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_D32_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_DEPTH_STENCIL.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        device.CreateTexture2D(&desc, None, Some(&mut output))?;
        output.unwrap()
    };
    let mut view = None;
    unsafe { device.CreateDepthStencilView(&texture, None, Some(&mut view))? };
    Ok((texture, view))
}

#[inline]
fn set_rasterizer_state(device: &ID3D11Device, device_context: &ID3D11DeviceContext) -> Result<()> {
    let desc = D3D11_RASTERIZER_DESC {
        FillMode: D3D11_FILL_SOLID,
        CullMode: D3D11_CULL_NONE,
        FrontCounterClockwise: false.into(),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: true.into(),
        ScissorEnable: false.into(),
        MultisampleEnable: true.into(),
        AntialiasedLineEnable: false.into(),
    };
    let rasterizer_state = unsafe {
        let mut state = None;
        device.CreateRasterizerState(&desc, Some(&mut state))?;
        state.unwrap()
    };
    unsafe { device_context.RSSetState(&rasterizer_state) };
    Ok(())
}

// https://learn.microsoft.com/en-us/windows/win32/api/d3d11/ns-d3d11-d3d11_blend_desc
#[inline]
fn create_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC_ALPHA;
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

/// Blends a premultiplied color, as an offscreen layer's texture holds.
fn create_premultiplied_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

fn create_disabled_depth_stencil_state(device: &ID3D11Device) -> Result<ID3D11DepthStencilState> {
    let desc = D3D11_DEPTH_STENCIL_DESC {
        DepthEnable: false.into(),
        DepthWriteMask: D3D11_DEPTH_WRITE_MASK_ZERO,
        DepthFunc: D3D11_COMPARISON_ALWAYS,
        ..Default::default()
    };
    unsafe {
        let mut state = None;
        device.CreateDepthStencilState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_opaque_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = false.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_ZERO;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_ZERO;
    desc.RenderTarget[0].RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_depth_stencil_state(
    device: &ID3D11Device,
    write_mask: D3D11_DEPTH_WRITE_MASK,
) -> Result<ID3D11DepthStencilState> {
    let stencil_op = D3D11_DEPTH_STENCILOP_DESC {
        StencilFailOp: D3D11_STENCIL_OP_KEEP,
        StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
        StencilPassOp: D3D11_STENCIL_OP_KEEP,
        StencilFunc: D3D11_COMPARISON_ALWAYS,
    };
    let desc = D3D11_DEPTH_STENCIL_DESC {
        DepthEnable: true.into(),
        DepthWriteMask: write_mask,
        DepthFunc: D3D11_COMPARISON_GREATER,
        StencilEnable: false.into(),
        StencilReadMask: D3D11_DEFAULT_STENCIL_READ_MASK as u8,
        StencilWriteMask: D3D11_DEFAULT_STENCIL_WRITE_MASK as u8,
        FrontFace: stencil_op,
        BackFace: stencil_op,
    };
    unsafe {
        let mut state = None;
        device.CreateDepthStencilState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_blend_state_for_subpixel_rendering(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    desc.RenderTarget[0].BlendEnable = true.into();
    desc.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    desc.RenderTarget[0].SrcBlend = D3D11_BLEND_SRC1_COLOR;
    desc.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC1_COLOR;
    // It does not make sense to draw transparent subpixel-rendered text, since it cannot be meaningfully alpha-blended onto anything else.
    desc.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    desc.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_ZERO;
    desc.RenderTarget[0].RenderTargetWriteMask =
        D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8 & !D3D11_COLOR_WRITE_ENABLE_ALPHA.0 as u8;

    unsafe {
        let mut state = None;
        device.CreateBlendState(&desc, Some(&mut state))?;
        Ok(state.unwrap())
    }
}

#[inline]
fn create_vertex_shader(device: &ID3D11Device, bytes: &[u8]) -> Result<ID3D11VertexShader> {
    unsafe {
        let mut shader = None;
        device.CreateVertexShader(bytes, None, Some(&mut shader))?;
        Ok(shader.unwrap())
    }
}

#[inline]
fn create_fragment_shader(device: &ID3D11Device, bytes: &[u8]) -> Result<ID3D11PixelShader> {
    unsafe {
        let mut shader = None;
        device.CreatePixelShader(bytes, None, Some(&mut shader))?;
        Ok(shader.unwrap())
    }
}

#[inline]
fn create_constant_buffer<T>(device: &ID3D11Device) -> Result<Option<ID3D11Buffer>> {
    const { assert!(std::mem::size_of::<T>() != 0 && std::mem::size_of::<T>().is_multiple_of(16)) };
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: std::mem::size_of::<T>() as u32,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer)) }?;
    Ok(buffer)
}

#[inline]
fn create_buffer(
    device: &ID3D11Device,
    element_size: usize,
    buffer_size: usize,
) -> Result<ID3D11Buffer> {
    let byte_width = element_size
        .checked_mul(buffer_size)
        .and_then(|size| u32::try_from(size).ok())
        .context("structured buffer size overflows u32")?;
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
        StructureByteStride: u32::try_from(element_size)
            .context("structured buffer stride overflows u32")?,
    };
    let mut buffer = None;
    unsafe { device.CreateBuffer(&desc, None, Some(&mut buffer)) }?;
    Ok(buffer.unwrap())
}

#[inline]
fn create_buffer_view(
    device: &ID3D11Device,
    buffer: &ID3D11Buffer,
) -> Result<Option<ID3D11ShaderResourceView>> {
    let mut view = None;
    unsafe { device.CreateShaderResourceView(buffer, None, Some(&mut view)) }?;
    Ok(view)
}

#[inline]
fn update_buffer<T>(
    device_context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    data: &[T],
) -> Result<()> {
    unsafe {
        let mut dest = std::mem::zeroed();
        device_context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut dest))?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), dest.pData as _, data.len());
        device_context.Unmap(buffer, 0);
    }
    Ok(())
}

#[inline]
fn update_batch_start(
    device_context: &ID3D11DeviceContext,
    buffer: &ID3D11Buffer,
    first_instance: u32,
) -> Result<()> {
    update_buffer(
        device_context,
        buffer,
        &[BatchParams {
            start_index: first_instance,
            _padding: [0; 3],
        }],
    )
}

#[inline]
fn set_pipeline_state(
    device_context: &ID3D11DeviceContext,
    buffer_view: &[Option<ID3D11ShaderResourceView>],
    topology: D3D_PRIMITIVE_TOPOLOGY,
    vertex_shader: &ID3D11VertexShader,
    fragment_shader: &ID3D11PixelShader,
    blend_state: &ID3D11BlendState,
    depth_stencil_state: &ID3D11DepthStencilState,
) {
    unsafe {
        device_context.VSSetShaderResources(1, Some(buffer_view));
        device_context.PSSetShaderResources(1, Some(buffer_view));
        device_context.IASetPrimitiveTopology(topology);
        device_context.VSSetShader(vertex_shader, None);
        device_context.PSSetShader(fragment_shader, None);
        device_context.OMSetBlendState(blend_state, None, 0xFFFFFFFF);
        device_context.OMSetDepthStencilState(depth_stencil_state, 0);
    }
}

#[cfg(debug_assertions)]
fn report_live_objects(device: &ID3D11Device) -> Result<()> {
    let debug_device: ID3D11Debug = device.cast()?;
    unsafe {
        debug_device.ReportLiveDeviceObjects(D3D11_RLDO_DETAIL)?;
    }
    Ok(())
}

const BUFFER_COUNT: usize = 3;

pub(crate) mod shader_resources {
    use anyhow::Result;

    #[cfg(debug_assertions)]
    use windows::{
        Win32::Graphics::Direct3D::{
            Fxc::{D3DCOMPILE_DEBUG, D3DCOMPILE_SKIP_OPTIMIZATION, D3DCompileFromFile},
            ID3DBlob,
        },
        core::{HSTRING, PCSTR},
    };

    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    pub(crate) enum ShaderModule {
        Quad,
        OpaqueQuad,
        Shadow,
        Underline,
        PathTile,
        MonochromeSprite,
        SubpixelSprite,
        PolychromeSprite,
        LayerComposite,
        LayerBlur,
    }

    #[derive(Copy, Clone, Debug, Eq, PartialEq)]
    pub(crate) enum ShaderTarget {
        Vertex,
        Fragment,
    }

    pub(crate) struct RawShaderBytes<'t> {
        inner: &'t [u8],

        #[cfg(debug_assertions)]
        _blob: ID3DBlob,
    }

    impl<'t> RawShaderBytes<'t> {
        pub(crate) fn new(module: ShaderModule, target: ShaderTarget) -> Result<Self> {
            #[cfg(not(debug_assertions))]
            {
                Ok(Self::from_bytes(module, target))
            }
            #[cfg(debug_assertions)]
            {
                let blob = build_shader_blob(module, target)?;
                let inner = unsafe {
                    std::slice::from_raw_parts(
                        blob.GetBufferPointer() as *const u8,
                        blob.GetBufferSize(),
                    )
                };
                Ok(Self { inner, _blob: blob })
            }
        }

        pub(crate) fn as_bytes(&'t self) -> &'t [u8] {
            self.inner
        }

        #[cfg(not(debug_assertions))]
        fn from_bytes(module: ShaderModule, target: ShaderTarget) -> Self {
            let bytes = match module {
                ShaderModule::Quad => match target {
                    ShaderTarget::Vertex => QUAD_VERTEX_BYTES,
                    ShaderTarget::Fragment => QUAD_FRAGMENT_BYTES,
                },
                ShaderModule::OpaqueQuad => match target {
                    ShaderTarget::Vertex => OPAQUE_QUAD_VERTEX_BYTES,
                    ShaderTarget::Fragment => OPAQUE_QUAD_FRAGMENT_BYTES,
                },
                ShaderModule::Shadow => match target {
                    ShaderTarget::Vertex => SHADOW_VERTEX_BYTES,
                    ShaderTarget::Fragment => SHADOW_FRAGMENT_BYTES,
                },
                ShaderModule::Underline => match target {
                    ShaderTarget::Vertex => UNDERLINE_VERTEX_BYTES,
                    ShaderTarget::Fragment => UNDERLINE_FRAGMENT_BYTES,
                },
                ShaderModule::PathTile => match target {
                    ShaderTarget::Vertex => PATH_TILE_VERTEX_BYTES,
                    ShaderTarget::Fragment => PATH_TILE_FRAGMENT_BYTES,
                },
                ShaderModule::MonochromeSprite => match target {
                    ShaderTarget::Vertex => MONOCHROME_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => MONOCHROME_SPRITE_FRAGMENT_BYTES,
                },
                ShaderModule::SubpixelSprite => match target {
                    ShaderTarget::Vertex => SUBPIXEL_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => SUBPIXEL_SPRITE_FRAGMENT_BYTES,
                },
                ShaderModule::PolychromeSprite => match target {
                    ShaderTarget::Vertex => POLYCHROME_SPRITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => POLYCHROME_SPRITE_FRAGMENT_BYTES,
                },
                ShaderModule::LayerComposite => match target {
                    ShaderTarget::Vertex => LAYER_COMPOSITE_VERTEX_BYTES,
                    ShaderTarget::Fragment => LAYER_COMPOSITE_FRAGMENT_BYTES,
                },
                ShaderModule::LayerBlur => match target {
                    ShaderTarget::Vertex => LAYER_BLUR_VERTEX_BYTES,
                    ShaderTarget::Fragment => LAYER_BLUR_FRAGMENT_BYTES,
                },
            };
            Self { inner: bytes }
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn build_shader_blob(entry: ShaderModule, target: ShaderTarget) -> Result<ID3DBlob> {
        unsafe {
            use windows::Win32::Graphics::{
                Direct3D::ID3DInclude, Hlsl::D3D_COMPILE_STANDARD_FILE_INCLUDE,
            };

            let entry = format!(
                "{}_{}\0",
                entry.as_str(),
                match target {
                    ShaderTarget::Vertex => "vertex",
                    ShaderTarget::Fragment => "fragment",
                }
            );
            let target = match target {
                ShaderTarget::Vertex => "vs_4_1\0",
                ShaderTarget::Fragment => "ps_4_1\0",
            };

            let mut compile_blob = None;
            let mut error_blob = None;
            let shader_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("src/shaders.hlsl")
                .canonicalize()?;

            let entry_point = PCSTR::from_raw(entry.as_ptr());
            let target_cstr = PCSTR::from_raw(target.as_ptr());

            // really dirty trick because winapi bindings are unhappy otherwise
            let include_handler = &std::mem::transmute::<usize, ID3DInclude>(
                D3D_COMPILE_STANDARD_FILE_INCLUDE as usize,
            );

            let ret = D3DCompileFromFile(
                &HSTRING::from(shader_path.to_str().unwrap()),
                None,
                include_handler,
                entry_point,
                target_cstr,
                D3DCOMPILE_DEBUG | D3DCOMPILE_SKIP_OPTIMIZATION,
                0,
                &mut compile_blob,
                Some(&mut error_blob),
            );
            if ret.is_err() {
                let Some(error_blob) = error_blob else {
                    return Err(anyhow::anyhow!("{ret:?}"));
                };

                let error_string =
                    std::ffi::CStr::from_ptr(error_blob.GetBufferPointer() as *const i8)
                        .to_string_lossy();
                log::error!("Shader compile error: {}", error_string);
                return Err(anyhow::anyhow!("Compile error: {}", error_string));
            }
            Ok(compile_blob.unwrap())
        }
    }

    #[cfg(not(debug_assertions))]
    include!(concat!(env!("OUT_DIR"), "/shaders_bytes.rs"));

    #[cfg(debug_assertions)]
    impl ShaderModule {
        pub fn as_str(self) -> &'static str {
            match self {
                ShaderModule::Quad => "quad",
                ShaderModule::OpaqueQuad => "opaque_quad",
                ShaderModule::Shadow => "shadow",
                ShaderModule::Underline => "underline",
                ShaderModule::PathTile => "path_tile",
                ShaderModule::MonochromeSprite => "monochrome_sprite",
                ShaderModule::SubpixelSprite => "subpixel_sprite",
                ShaderModule::PolychromeSprite => "polychrome_sprite",
                ShaderModule::LayerComposite => "layer_composite",
                ShaderModule::LayerBlur => "layer_blur",
            }
        }
    }
}

/// A DirectX renderer with no window: it draws scenes into an offscreen texture and reads
/// them back as images, for headless rendering and screenshots (Astryx patch R26). The
/// Windows counterpart of macOS's `MetalHeadlessRenderer` and Linux's
/// `WgpuHeadlessRenderer`.
#[cfg(feature = "test-support")]
pub struct DirectXHeadlessRenderer {
    renderer: DirectXRenderer,
}

#[cfg(feature = "test-support")]
impl DirectXHeadlessRenderer {
    /// A renderer on the system's default adapter.
    pub fn new() -> Result<Self> {
        let devices = DirectXDevices::new().context("Creating DirectX devices")?;
        Ok(Self {
            renderer: DirectXRenderer::new_headless(&devices)?,
        })
    }
}

#[cfg(feature = "test-support")]
impl gpui::PlatformHeadlessRenderer for DirectXHeadlessRenderer {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<image::RgbaImage> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid headless render target size: {size:?}"
        );
        self.renderer.resize(size)?;
        self.renderer
            .render_to_image(scene, WindowBackgroundAppearance::Opaque)
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        anyhow::ensure!(
            size.width.0 > 0 && size.height.0 > 0,
            "invalid headless render target size: {size:?}"
        );
        self.renderer.resize(size)?;
        self.renderer
            .render(scene, WindowBackgroundAppearance::Opaque)
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.renderer.sprite_atlas()
    }
}
