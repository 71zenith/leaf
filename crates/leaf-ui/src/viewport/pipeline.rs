use std::ops::Range;
use std::sync::Mutex;

use bytemuck::{Pod, Zeroable};
use iced::Rectangle;
use iced::wgpu;
use iced::widget::shader::{Pipeline, Primitive, Viewport};
use rustc_hash::FxHashMap;

use leaf_core::config::RgbColor;
use leaf_core::pane::ShaderMode;
use leaf_core::render::TileId;

use super::{DrawPageQuad, DrawSolidRect, GpuSyncOp, SharedGpuSync};

#[derive(Debug)]
pub struct ViewportPrimitive {
    pub primitive_id: u64,
    pub void_color: RgbColor,
    pub dark_paper: RgbColor,
    pub dark_ink: RgbColor,
    pub sepia_paper: RgbColor,
    pub sepia_ink: RgbColor,
    pub pages: Vec<DrawPageQuad>,
    pub frame_rects: Vec<DrawSolidRect>,
    pub overlay_rects: Vec<DrawSolidRect>,
    pub gpu_sync: SharedGpuSync,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GlobalsUniform {
    target_size: [f32; 2],
    target_is_srgb: u32,
    _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PageUniform {
    rect_phys: [f32; 4],
    uv_rect: [f32; 4],
    dark_bg: [f32; 4],
    dark_fg: [f32; 4],
    shader_mode: u32,
    _pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SolidInstance {
    rect_phys: [f32; 4],
    color: [f32; 4],
}

const SOLID_INSTANCE_ATTRS: [wgpu::VertexAttribute; 2] = wgpu::vertex_attr_array![
    0 => Float32x4,
    1 => Float32x4,
];

fn srgb_to_linear_channel(channel: f32) -> f32 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn prepare_solid_color(color: [f32; 4], target_is_srgb: u32) -> [f32; 4] {
    if target_is_srgb == 1 {
        [
            srgb_to_linear_channel(color[0]),
            srgb_to_linear_channel(color[1]),
            srgb_to_linear_channel(color[2]),
            color[3],
        ]
    } else {
        color
    }
}

/// Cap on pooled GPU textures so uniform-size page scrolling reuses them without unbounded VRAM.
const MAX_POOLED_TEXTURES: usize = 16;

struct GpuTile {
    texture: wgpu::Texture,
    _view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
}

struct PreparedPageCall {
    tile_id: TileId,
    dyn_offset: u32,
}

#[derive(Default)]
struct FramePrepared {
    skip: bool,
    target_w: u32,
    target_h: u32,
    scissor: [u32; 4],
    before_range: Range<u32>,
    pages: Vec<PreparedPageCall>,
    after_range: Range<u32>,
}

pub struct ViewportPipeline {
    target_is_srgb: u32,
    last_target_size: (u32, u32),
    globals_buffer: wgpu::Buffer,
    sampler: wgpu::Sampler,
    group0_bind_group: wgpu::BindGroup,
    solid_instance_buffer: wgpu::Buffer,
    solid_instance_cap: usize,
    solid_staging: Vec<SolidInstance>,
    group0_layout: wgpu::BindGroupLayout,
    tex_layout: wgpu::BindGroupLayout,
    page_pipeline: wgpu::RenderPipeline,
    solid_pipeline: wgpu::RenderPipeline,
    textures: FxHashMap<TileId, GpuTile>,
    texture_pool: FxHashMap<(u32, u32), Vec<GpuTile>>,
    texture_pool_count: usize,
    prepared: Mutex<FxHashMap<u64, FramePrepared>>,
    page_uniform_buffer: wgpu::Buffer,
    page_uniform_stride: usize,
    page_uniform_cap: usize,
    page_staging: Vec<u8>,
}

impl Pipeline for ViewportPipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, format: wgpu::TextureFormat) -> Self {
        let target_is_srgb = u32::from(format.is_srgb());
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("leaf.viewport.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("leaf.viewport.sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let globals_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("leaf.viewport.globals"),
            size: std::mem::size_of::<GlobalsUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let uniform_align = device.limits().min_uniform_buffer_offset_alignment.max(1) as usize;
        let page_uniform_stride =
            std::mem::size_of::<PageUniform>().div_ceil(uniform_align) * uniform_align;
        let initial_page_cap = 32usize;
        let page_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("leaf.viewport.page_uniforms"),
            size: (initial_page_cap * page_uniform_stride) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let group0_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("leaf.viewport.group0_layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: std::num::NonZeroU64::new(
                            std::mem::size_of::<PageUniform>() as u64,
                        ),
                    },
                    count: None,
                },
            ],
        });

        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("leaf.viewport.tex_layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });

        let page_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("leaf.viewport.page_pipeline_layout"),
            bind_group_layouts: &[Some(&group0_layout), Some(&tex_layout)],
            immediate_size: 0,
        });

        let solid_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("leaf.viewport.solid_pipeline_layout"),
                bind_group_layouts: &[Some(&group0_layout)],
                immediate_size: 0,
            });

        let page_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("leaf.viewport.page_pipeline"),
            layout: Some(&page_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("page_vs"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("page_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let solid_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("leaf.viewport.solid_pipeline"),
            layout: Some(&solid_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("solid_vs"),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<SolidInstance>() as wgpu::BufferAddress,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &SOLID_INSTANCE_ATTRS,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("solid_fs"),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let group0_bind_group = Self::build_group0_bind_group(
            device,
            &group0_layout,
            &globals_buffer,
            &sampler,
            &page_uniform_buffer,
        );

        let initial_cap = 128usize;
        let solid_instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("leaf.viewport.solid_instances"),
            size: (initial_cap * std::mem::size_of::<SolidInstance>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        tracing::info!(
            ?format,
            target_is_srgb,
            page_uniform_stride,
            initial_page_cap,
            initial_solid_cap = initial_cap,
            "ViewportPipeline initialized"
        );

        Self {
            target_is_srgb,
            last_target_size: (0, 0),
            globals_buffer,
            sampler,
            group0_bind_group,
            solid_instance_buffer,
            solid_instance_cap: initial_cap,
            solid_staging: Vec::with_capacity(initial_cap),
            group0_layout,
            tex_layout,
            page_pipeline,
            solid_pipeline,
            textures: FxHashMap::default(),
            texture_pool: FxHashMap::default(),
            texture_pool_count: 0,
            prepared: Mutex::new(FxHashMap::default()),
            page_uniform_buffer,
            page_uniform_stride,
            page_uniform_cap: initial_page_cap,
            page_staging: Vec::with_capacity(initial_page_cap * page_uniform_stride),
        }
    }

    fn trim(&mut self) {
        if let Ok(mut prep) = self.prepared.lock() {
            prep.clear();
        }
        self.solid_staging.clear();
        self.page_staging.clear();
        tracing::debug!(
            textures = self.textures.len(),
            pooled = self.texture_pool_count,
            "ViewportPipeline trimmed"
        );
    }
}

impl ViewportPipeline {
    fn build_group0_bind_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals_buffer: &wgpu::Buffer,
        sampler: &wgpu::Sampler,
        page_uniform_buffer: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("leaf.viewport.group0_bg"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: page_uniform_buffer,
                        offset: 0,
                        size: std::num::NonZeroU64::new(std::mem::size_of::<PageUniform>() as u64),
                    }),
                },
            ],
        })
    }

    fn push_solid(&mut self, rect_phys: [f32; 4], color: [f32; 4]) {
        self.solid_staging.push(SolidInstance {
            rect_phys,
            color: prepare_solid_color(color, self.target_is_srgb),
        });
    }

    fn push_page_call(&mut self, tile_id: TileId, uniform: PageUniform) -> PreparedPageCall {
        let dyn_offset = self.page_staging.len() as u32;
        let bytes = bytemuck::bytes_of(&uniform);
        self.page_staging.extend_from_slice(bytes);
        let pad = self.page_uniform_stride - bytes.len();
        if pad > 0 {
            self.page_staging.resize(self.page_staging.len() + pad, 0);
        }
        PreparedPageCall {
            tile_id,
            dyn_offset,
        }
    }
}

impl Primitive for ViewportPrimitive {
    type Pipeline = ViewportPipeline;

    fn prepare(
        &self,
        pipeline: &mut Self::Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bounds: &Rectangle,
        viewport: &Viewport,
    ) {
        // Replay in enqueue order (lockstep with CPU LRU): a later eviction must remove it,
        // a clear must not be undone by an earlier upload; the lock is dropped before wgpu calls.
        let ops: Vec<GpuSyncOp> = {
            let mut sync = self.gpu_sync.lock().expect("gpu sync lock poisoned");
            if sync.ops.is_empty() {
                Vec::new()
            } else {
                let drained = std::mem::take(&mut sync.ops);
                // Dedupe uploads to the last per tile, preserving that occurrence's position.
                let mut last_upload_at: FxHashMap<TileId, usize> = FxHashMap::default();
                for (i, op) in drained.iter().enumerate() {
                    if let GpuSyncOp::Upload(u) = op {
                        last_upload_at.insert(u.tile_id, i);
                    }
                }
                drained
                    .into_iter()
                    .enumerate()
                    .filter(|(i, op)| match op {
                        GpuSyncOp::Upload(u) => {
                            if u.width == 0 || u.height == 0 {
                                tracing::warn!(
                                    tile_id = ?u.tile_id,
                                    width = u.width,
                                    height = u.height,
                                    "skipping zero-size GPU tile upload"
                                );
                                return false;
                            }
                            last_upload_at.get(&u.tile_id).copied() == Some(*i)
                        }
                        _ => true,
                    })
                    .map(|(_, op)| op)
                    .collect()
            }
        };
        for op in ops {
            let upload = match op {
                GpuSyncOp::ClearAll => {
                    tracing::debug!(
                        evicted_active = pipeline.textures.len(),
                        evicted_pool = pipeline.texture_pool_count,
                        "GPU ClearAll"
                    );
                    pipeline.textures.clear();
                    pipeline.texture_pool.clear();
                    pipeline.texture_pool_count = 0;
                    continue;
                }
                GpuSyncOp::Evict(tid) => {
                    if let Some(tile) = pipeline.textures.remove(&tid) {
                        if pipeline.texture_pool_count < MAX_POOLED_TEXTURES {
                            let (w, h) = (tile.width, tile.height);
                            pipeline.texture_pool.entry((w, h)).or_default().push(tile);
                            pipeline.texture_pool_count += 1;
                            tracing::trace!(
                                ?tid,
                                w,
                                h,
                                pool_count = pipeline.texture_pool_count,
                                "GPU tile evicted to pool"
                            );
                        } else {
                            tracing::trace!(?tid, "GPU tile evicted and dropped (pool full)");
                        }
                    }
                    continue;
                }
                GpuSyncOp::Upload(u) => u,
            };
            let size = wgpu::Extent3d {
                width: upload.width,
                height: upload.height,
                depth_or_array_layers: 1,
            };
            // Recycle an evicted same-size texture; fixed-size pages hit this on most scrolls.
            let recycled = pipeline
                .texture_pool
                .get_mut(&(upload.width, upload.height))
                .and_then(|bucket| {
                    let tile = bucket.pop()?;
                    pipeline.texture_pool_count = pipeline.texture_pool_count.saturating_sub(1);
                    Some(tile)
                });
            let gpu_tile = match recycled {
                Some(tile) => {
                    tracing::trace!(
                        tile_id = ?upload.tile_id,
                        w = upload.width,
                        h = upload.height,
                        pool_count = pipeline.texture_pool_count,
                        "GPU tile upload (recycled from pool)"
                    );
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &tile.texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &upload.rgba,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(upload.width * 4),
                            rows_per_image: Some(upload.height),
                        },
                        size,
                    );
                    tile
                }
                None => {
                    tracing::trace!(
                        tile_id = ?upload.tile_id,
                        w = upload.width,
                        h = upload.height,
                        "GPU tile upload (new texture)"
                    );
                    let texture = device.create_texture(&wgpu::TextureDescriptor {
                        label: Some("leaf.page_tex"),
                        size,
                        mip_level_count: 1,
                        sample_count: 1,
                        dimension: wgpu::TextureDimension::D2,
                        format: wgpu::TextureFormat::Rgba8Unorm,
                        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                        view_formats: &[],
                    });
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &texture,
                            mip_level: 0,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &upload.rgba,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(upload.width * 4),
                            rows_per_image: Some(upload.height),
                        },
                        size,
                    );
                    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("leaf.page_tex_bg"),
                        layout: &pipeline.tex_layout,
                        entries: &[wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        }],
                    });
                    GpuTile {
                        texture,
                        _view: view,
                        bind_group,
                        width: upload.width,
                        height: upload.height,
                    }
                }
            };
            pipeline.textures.insert(upload.tile_id, gpu_tile);
        }

        // 2. Clamp scissor strictly to (0, 0, target_w, target_h).
        let target_w = viewport.physical_width();
        let target_h = viewport.physical_height();
        let scale = viewport.scale_factor();

        let phys_x0 = (bounds.x * scale).floor() as i64;
        let phys_y0 = (bounds.y * scale).floor() as i64;
        // Floor both edges: a ceiled far edge can paint 1px past the pane at fractional scale.
        let phys_x1 = ((bounds.x + bounds.width) * scale).floor() as i64;
        let phys_y1 = ((bounds.y + bounds.height) * scale).floor() as i64;

        let sx0 = phys_x0.clamp(0, target_w as i64) as u32;
        let sy0 = phys_y0.clamp(0, target_h as i64) as u32;
        let sx1 = phys_x1.clamp(0, target_w as i64) as u32;
        let sy1 = phys_y1.clamp(0, target_h as i64) as u32;
        let sw = sx1.saturating_sub(sx0);
        let sh = sy1.saturating_sub(sy0);

        if target_w == 0 || target_h == 0 || sw == 0 || sh == 0 {
            let mut prep = pipeline.prepared.lock().expect("prepared lock");
            prep.insert(
                self.primitive_id,
                FramePrepared {
                    skip: true,
                    ..Default::default()
                },
            );
            return;
        }

        if pipeline.last_target_size != (target_w, target_h) {
            let globals = GlobalsUniform {
                target_size: [target_w as f32, target_h as f32],
                target_is_srgb: pipeline.target_is_srgb,
                _pad: 0,
            };
            queue.write_buffer(&pipeline.globals_buffer, 0, bytemuck::bytes_of(&globals));
            pipeline.last_target_size = (target_w, target_h);
        }

        let page_staging_start = pipeline.page_staging.len();
        let solid_staging_start = pipeline.solid_staging.len();
        let before_start = pipeline.solid_staging.len() as u32;
        let mut pages = Vec::new();

        pipeline.push_solid(
            [
                bounds.x * scale,
                bounds.y * scale,
                bounds.width * scale,
                bounds.height * scale,
            ],
            self.void_color.to_array(),
        );

        for page in &self.pages {
            let x0 = ((bounds.x + page.rect.x) * scale).round();
            let y0 = ((bounds.y + page.rect.y) * scale).round();
            let x1 = ((bounds.x + page.rect.x + page.rect.width) * scale).round();
            let y1 = ((bounds.y + page.rect.y + page.rect.height) * scale).round();
            let rect_x = x0;
            let rect_y = y0;
            let rect_w = (x1 - x0).max(1.0);
            let rect_h = (y1 - y0).max(1.0);

            if let Some(tid) = page.tile_id
                && pipeline.textures.contains_key(&tid)
            {
                let (background, foreground) = match page.shader_mode {
                    ShaderMode::Sepia => (self.sepia_paper.to_array(), self.sepia_ink.to_array()),
                    _ => (self.dark_paper.to_array(), self.dark_ink.to_array()),
                };
                let uniform = PageUniform {
                    rect_phys: [rect_x, rect_y, rect_w, rect_h],
                    uv_rect: page.uv_rect,
                    dark_bg: background,
                    dark_fg: foreground,
                    shader_mode: page.shader_mode.as_u32(),
                    _pad: [0; 3],
                };
                pages.push(pipeline.push_page_call(tid, uniform));
                continue;
            }

            // Preserved-image sub-quads have UV sub-rects; never emit a white
            // placeholder over a dark/sepia page while its tile is not yet resident.
            if page.uv_rect != [0.0, 0.0, 1.0, 1.0] && page.shader_mode == ShaderMode::None {
                continue;
            }

            // Placeholder paper quad while tile rasterizes on worker pool.
            let paper = match page.shader_mode {
                ShaderMode::None => [1.0, 1.0, 1.0, 1.0],
                ShaderMode::Dark => self.dark_paper.to_array(),
                ShaderMode::Sepia => self.sepia_paper.to_array(),
            };
            pipeline.push_solid([rect_x, rect_y, rect_w, rect_h], paper);
        }
        let before_end = pipeline.solid_staging.len() as u32;

        let after_start = before_end;
        // Crisp 1px physical outer perimeter frames around single/spread rows.
        for frame in &self.frame_rects {
            push_perimeter_frame(
                pipeline,
                frame_phys_rect(bounds, &frame.rect, scale),
                frame.color,
            );
        }

        for ov in &self.overlay_rects {
            let rect_phys = frame_phys_rect(bounds, &ov.rect, scale);
            if ov.color[3] > 0.0 {
                pipeline.push_solid(rect_phys, ov.color);
            }
            if let Some(bcol) = ov.border_color {
                push_perimeter_frame(pipeline, rect_phys, bcol);
            }
        }
        let after_end = pipeline.solid_staging.len() as u32;

        if !pipeline.page_staging.is_empty() {
            let needed_pages = pipeline.page_staging.len() / pipeline.page_uniform_stride;
            let mut reallocated = false;
            if needed_pages > pipeline.page_uniform_cap {
                pipeline.page_uniform_cap = needed_pages.next_power_of_two();
                pipeline.page_uniform_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("leaf.viewport.page_uniforms"),
                    size: (pipeline.page_uniform_cap * pipeline.page_uniform_stride) as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                pipeline.group0_bind_group = ViewportPipeline::build_group0_bind_group(
                    device,
                    &pipeline.group0_layout,
                    &pipeline.globals_buffer,
                    &pipeline.sampler,
                    &pipeline.page_uniform_buffer,
                );
                tracing::debug!(
                    new_cap = pipeline.page_uniform_cap,
                    bytes = pipeline.page_uniform_cap * pipeline.page_uniform_stride,
                    "reallocated page uniform buffer"
                );
                reallocated = true;
            }
            if reallocated {
                queue.write_buffer(&pipeline.page_uniform_buffer, 0, &pipeline.page_staging);
            } else if pipeline.page_staging.len() > page_staging_start {
                queue.write_buffer(
                    &pipeline.page_uniform_buffer,
                    page_staging_start as u64,
                    &pipeline.page_staging[page_staging_start..],
                );
            }
        }

        let mut solid_reallocated = false;
        if pipeline.solid_staging.len() > pipeline.solid_instance_cap {
            pipeline.solid_instance_cap = pipeline.solid_staging.len().next_power_of_two();
            pipeline.solid_instance_buffer = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("leaf.viewport.solid_instances"),
                size: (pipeline.solid_instance_cap * std::mem::size_of::<SolidInstance>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            tracing::debug!(
                new_cap = pipeline.solid_instance_cap,
                bytes = pipeline.solid_instance_cap * std::mem::size_of::<SolidInstance>(),
                "reallocated solid instance buffer"
            );
            solid_reallocated = true;
        }
        if !pipeline.solid_staging.is_empty() {
            if solid_reallocated {
                queue.write_buffer(
                    &pipeline.solid_instance_buffer,
                    0,
                    bytemuck::cast_slice(&pipeline.solid_staging),
                );
            } else if pipeline.solid_staging.len() > solid_staging_start {
                let offset = (solid_staging_start * std::mem::size_of::<SolidInstance>()) as u64;
                queue.write_buffer(
                    &pipeline.solid_instance_buffer,
                    offset,
                    bytemuck::cast_slice(&pipeline.solid_staging[solid_staging_start..]),
                );
            }
        }

        let mut prep = pipeline.prepared.lock().expect("prepared lock");
        prep.insert(
            self.primitive_id,
            FramePrepared {
                skip: false,
                target_w,
                target_h,
                scissor: [sx0, sy0, sw, sh],
                before_range: before_start..before_end,
                pages,
                after_range: after_start..after_end,
            },
        );
    }

    fn draw(&self, pipeline: &Self::Pipeline, render_pass: &mut wgpu::RenderPass<'_>) -> bool {
        let mut prep_map = pipeline.prepared.lock().expect("prepared lock");
        let Some(prep) = prep_map.remove(&self.primitive_id) else {
            return true;
        };
        if prep.skip {
            return true;
        }

        render_pass.set_viewport(
            0.0,
            0.0,
            prep.target_w as f32,
            prep.target_h as f32,
            0.0,
            1.0,
        );
        render_pass.set_scissor_rect(
            prep.scissor[0],
            prep.scissor[1],
            prep.scissor[2],
            prep.scissor[3],
        );

        if !prep.before_range.is_empty() {
            render_pass.set_pipeline(&pipeline.solid_pipeline);
            render_pass.set_bind_group(0, &pipeline.group0_bind_group, &[0]);
            render_pass.set_vertex_buffer(0, pipeline.solid_instance_buffer.slice(..));
            render_pass.draw(0..6, prep.before_range);
        }

        if !prep.pages.is_empty() {
            render_pass.set_pipeline(&pipeline.page_pipeline);
            for page in &prep.pages {
                if let Some(gpu_tile) = pipeline.textures.get(&page.tile_id) {
                    render_pass.set_bind_group(0, &pipeline.group0_bind_group, &[page.dyn_offset]);
                    render_pass.set_bind_group(1, &gpu_tile.bind_group, &[]);
                    render_pass.draw(0..6, 0..1);
                } else {
                    tracing::warn!(
                        tile_id = ?page.tile_id,
                        "missing GPU tile texture at draw time"
                    );
                }
            }
        }

        if !prep.after_range.is_empty() {
            render_pass.set_pipeline(&pipeline.solid_pipeline);
            render_pass.set_bind_group(0, &pipeline.group0_bind_group, &[0]);
            render_pass.set_vertex_buffer(0, pipeline.solid_instance_buffer.slice(..));
            render_pass.draw(0..6, prep.after_range);
        }

        true
    }
}

/// Physical-pixel rect for a perimeter frame: near edges round, far edges floor to
/// match the scissor, which would otherwise clip the bottom/right 1px border.
fn frame_phys_rect(bounds: &Rectangle, rect: &Rectangle, scale: f32) -> [f32; 4] {
    let x0 = ((bounds.x + rect.x) * scale).round();
    let y0 = ((bounds.y + rect.y) * scale).round();
    let x1 = ((bounds.x + rect.x + rect.width) * scale).floor();
    let y1 = ((bounds.y + rect.y + rect.height) * scale).floor();
    [x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)]
}

fn push_perimeter_frame(pipeline: &mut ViewportPipeline, rect_phys: [f32; 4], color: [f32; 4]) {
    let [frame_x, frame_y, frame_w, frame_h] = rect_phys;
    pipeline.push_solid([frame_x, frame_y, frame_w, 1.0], color);
    pipeline.push_solid([frame_x, frame_y + frame_h - 1.0, frame_w, 1.0], color);
    pipeline.push_solid([frame_x, frame_y, 1.0, frame_h], color);
    pipeline.push_solid([frame_x + frame_w - 1.0, frame_y, 1.0, frame_h], color);
}
