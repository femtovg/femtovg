//! `CommandType::CoverageMasks` on the GPU: a frame's masks are one pass and
//! one more for each image they go into, however many they are. The first
//! draws every edge as one instance into a float target, adding the signed
//! area it sweeps; the others draw the masks' rects into their image, folding
//! the sums by the fill rule. The images lie side by side in the float target.

use std::collections::HashMap;

use crate::{renderer::CoverageMasks, FillRule};

/// An edge, or a mask's rect with its rule where the edge would be: both
/// draws read their instances from one buffer.
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    edge: [f32; 4],
    rect: [u16; 4],
}

const INSTANCE_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: size_of::<Instance>() as u64,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Uint16x4],
};

/// The format the sums are kept in: an edge adds up to a whole texel, and a
/// winding of a few fits half floats with room for 1/1024 of a texel.
pub(super) const SUMS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

#[derive(Debug)]
pub(super) struct CoveragePass {
    edge_pipeline: wgpu::RenderPipeline,
    cell_pipeline: wgpu::RenderPipeline,
    /// Zeroes the rects of new masks in an image of sums, ahead of their edges.
    clear_pipeline: wgpu::RenderPipeline,
    /// The bind group of the edges drawn straight into an image of sums: its size.
    sum_sizes: HashMap<[u32; 2], wgpu::BindGroup>,
    edge_layout: wgpu::BindGroupLayout,
    cell_layout: wgpu::BindGroupLayout,
    instances: wgpu::Buffer,
    /// The float target, as large as the largest frame of masks so far.
    sums: Option<wgpu::Texture>,
    /// The bind group of the edges: the float target's size.
    edge_group: Option<wgpu::BindGroup>,
    /// The bind group of the cells of an image size: the size and the float target.
    sizes: HashMap<[u32; 2], wgpu::BindGroup>,
    staged: Vec<Instance>,
    /// The frame's commands, each one image's masks, summed in the float target.
    batches: Vec<Batch>,
    /// The frame's commands for images that keep the sums themselves.
    sum_batches: Vec<SumBatch>,
    packing: Packing,
}

/// Where the next image's sums go in the float target: in rows, left to right.
#[derive(Debug, Default)]
struct Packing {
    /// How many times the target was full and started over this frame.
    sheet: u32,
    next: [u32; 2],
    row_height: u32,
    /// The size the sheets need.
    extent: [u32; 2],
}

/// The sums of as many images as fit this much share an edge pass: eight glyph
/// atlas textures, 4 MiB of half floats.
const SHEET_SIZE: [u32; 2] = [2048, 1024];

impl Packing {
    fn place(&mut self, size: [u32; 2]) -> (u32, [u32; 2]) {
        if self.next[0] > 0 && self.next[0] + size[0] > SHEET_SIZE[0] {
            self.next = [0, self.next[1] + self.row_height];
            self.row_height = 0;
        }
        if self.next[1] > 0 && self.next[1] + size[1] > SHEET_SIZE[1] {
            self.sheet += 1;
            self.next = [0, 0];
            self.row_height = 0;
        }
        let origin = self.next;
        self.next[0] += size[0];
        self.row_height = self.row_height.max(size[1]);
        self.extent = [
            self.extent[0].max(origin[0] + size[0]),
            self.extent[1].max(origin[1] + size[1]),
        ];
        (self.sheet, origin)
    }
}

/// The instances of one command, the masks of one image: its edges, then its cells.
#[derive(Debug)]
struct Batch {
    texture: wgpu::Texture,
    /// The edge pass the image's sums are in.
    sheet: u32,
    edges: std::ops::Range<u32>,
    cells: std::ops::Range<u32>,
}

/// The instances of one command for an image that holds the sums themselves: its edges
/// are drawn into it, after its cells' rects are zeroed, and nothing is folded.
#[derive(Debug)]
struct SumBatch {
    texture: wgpu::Texture,
    edges: std::ops::Range<u32>,
    cells: std::ops::Range<u32>,
}

impl CoveragePass {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::include_wgsl!("coverage.wgsl"));
        let size_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let edge_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("femtovg coverage edges"),
            entries: &[size_entry],
        });
        let cell_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("femtovg coverage cells"),
            entries: &[
                size_entry,
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline = |label, layout: &wgpu::BindGroupLayout, vertex, fragment, target: wgpu::ColorTargetState| {
            let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &[Some(layout)],
                immediate_size: 0,
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some(vertex),
                    buffers: &[Some(INSTANCE_LAYOUT)],
                    compilation_options: Default::default(),
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(target)],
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
        let add = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        };
        let edge_pipeline = pipeline(
            "femtovg coverage edges",
            &edge_layout,
            "vs_edge",
            "fs_edge",
            wgpu::ColorTargetState {
                format: SUMS_FORMAT,
                blend: Some(wgpu::BlendState { color: add, alpha: add }),
                write_mask: wgpu::ColorWrites::RED,
            },
        );
        let cell_pipeline = pipeline(
            "femtovg coverage cells",
            &cell_layout,
            "vs_cell",
            "fs_cell",
            wgpu::TextureFormat::R8Unorm.into(),
        );
        let clear_pipeline = pipeline(
            "femtovg coverage clears",
            &edge_layout,
            "vs_cell",
            "fs_zero",
            wgpu::ColorTargetState {
                format: SUMS_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::RED,
            },
        );
        Self {
            edge_pipeline,
            cell_pipeline,
            clear_pipeline,
            sum_sizes: HashMap::new(),
            edge_layout,
            cell_layout,
            instances: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("femtovg coverage instances"),
                size: 4096,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            sums: None,
            edge_group: None,
            sizes: HashMap::new(),
            staged: Vec::new(),
            batches: Vec::new(),
            sum_batches: Vec::new(),
            packing: Packing::default(),
        }
    }

    /// Adds one command's masks to the frame's instances. The canvas sends an image's
    /// masks of a frame as one command; each command costs a pass of its own.
    pub(super) fn stage(&mut self, texture: &wgpu::Texture, masks: &CoverageMasks) {
        let (sheet, origin) = self.packing.place([texture.width(), texture.height()]);
        let first = self.staged.len() as u32;
        for cell in &masks.cells {
            let (start, count) = cell.edges;
            let edges = &masks.edges[start as usize..(start + count) as usize];
            let [x, y, width, height] = cell.rect;
            let rect = [x + origin[0] as u16, y + origin[1] as u16, width, height];
            self.staged.extend(edges.iter().map(|&edge| Instance { edge, rect }));
        }
        let cells = self.staged.len() as u32;
        self.staged.extend(masks.cells.iter().map(|cell| Instance {
            edge: [
                f32::from(u8::from(cell.fill_rule == FillRule::EvenOdd)),
                origin[0] as f32,
                origin[1] as f32,
                0.0,
            ],
            rect: cell.rect,
        }));
        self.batches.push(Batch {
            texture: texture.clone(),
            sheet,
            edges: first..cells,
            cells: cells..self.staged.len() as u32,
        });
    }

    /// Adds the masks of an image that keeps their sums (`SUMS_FORMAT`): its edges go
    /// into it as they are, where they lie, and a draw folds what it reads.
    pub(super) fn stage_sums(&mut self, texture: &wgpu::Texture, masks: &CoverageMasks) {
        let first = self.staged.len() as u32;
        for cell in &masks.cells {
            let (start, count) = cell.edges;
            let edges = &masks.edges[start as usize..(start + count) as usize];
            self.staged
                .extend(edges.iter().map(|&edge| Instance { edge, rect: cell.rect }));
        }
        let cells = self.staged.len() as u32;
        self.staged.extend(masks.cells.iter().map(|cell| Instance {
            edge: [0.0; 4],
            rect: cell.rect,
        }));
        self.sum_batches.push(SumBatch {
            texture: texture.clone(),
            edges: first..cells,
            cells: cells..self.staged.len() as u32,
        });
    }

    /// Whether the frame has masks staged.
    pub(super) fn is_empty(&self) -> bool {
        self.batches.is_empty() && self.sum_batches.is_empty()
    }

    /// The staged instances and the buffer they go into, grown to hold them.
    pub(super) fn instances(&mut self, device: &wgpu::Device) -> (&wgpu::Buffer, &[u8]) {
        let bytes: &[u8] = bytemuck::cast_slice(&self.staged);
        super::grow_buffer(
            device,
            &mut self.instances,
            bytes.len() as u64,
            "femtovg coverage instances",
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        );
        (&self.instances, bytes)
    }

    /// Encodes the passes of the staged masks and forgets them.
    pub(super) fn encode(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder) {
        // The images of sums first, each in a pass of its own: the rects of the new masks
        // zeroed, then their edges added. Nothing else of the frame's masks reads them.
        for batch in self.sum_batches.drain(..) {
            let size = [batch.texture.width(), batch.texture.height()];
            let edge_layout = &self.edge_layout;
            let group = self.sum_sizes.entry(size).or_insert_with(|| {
                use wgpu::util::DeviceExt;
                let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("femtovg coverage target size"),
                    contents: bytemuck::cast_slice(&[size[0] as f32, size[1] as f32, 0.0, 0.0]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: edge_layout,
                    entries: &[wgpu::BindGroupEntry {
                        binding: 0,
                        resource: uniform.as_entire_binding(),
                    }],
                })
            });
            let view = batch.texture.create_view(&super::base_level());
            let mut sums = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("femtovg coverage sums"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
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
                })
                .forget_lifetime();
            sums.set_bind_group(0, &*group, &[]);
            sums.set_vertex_buffer(0, self.instances.slice(..));
            sums.set_pipeline(&self.clear_pipeline);
            sums.draw(0..4, batch.cells.clone());
            sums.set_pipeline(&self.edge_pipeline);
            sums.draw(0..4, batch.edges.clone());
        }
        let batches = std::mem::take(&mut self.batches);
        if batches.is_empty() {
            self.batches = batches;
            self.staged.clear();
            self.packing = Packing::default();
            return;
        }
        let most = std::mem::take(&mut self.packing).extent;
        if self
            .sums
            .as_ref()
            .is_none_or(|sums| sums.width() < most[0] || sums.height() < most[1])
        {
            // Grown, never shrunk: the size takes part in every edge's position.
            let size = self
                .sums
                .as_ref()
                .map_or(most, |sums| [sums.width().max(most[0]), sums.height().max(most[1])]);
            self.sums = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("femtovg coverage sums"),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: SUMS_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            }));
            // The bind groups hold the old target.
            self.edge_group = None;
            self.sizes.clear();
        }
        let sums = self.sums.as_ref().expect("made above").create_view(&Default::default());
        let pass = |encoder: &mut wgpu::CommandEncoder, label, view: &wgpu::TextureView, load| {
            encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(label),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime()
        };
        let size_uniform = |size: [u32; 2]| {
            use wgpu::util::DeviceExt;
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("femtovg coverage target size"),
                contents: bytemuck::cast_slice(&[size[0] as f32, size[1] as f32, 0.0, 0.0]),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        };
        let sums_size = [sums.texture().width(), sums.texture().height()];
        let edge_layout = &self.edge_layout;
        let edge_group = self.edge_group.get_or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: edge_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: size_uniform(sums_size).as_entire_binding(),
                }],
            })
        });
        // Sheets fill one after the other, so a sheet's batches are neighbours.
        for sheet in batches.chunk_by(|a, b| a.sheet == b.sheet) {
            // The sums start from zero each time, which a tiler does without loading a texel.
            let mut edges = pass(
                encoder,
                "femtovg coverage edges",
                &sums,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            edges.set_pipeline(&self.edge_pipeline);
            edges.set_bind_group(0, &*edge_group, &[]);
            edges.set_vertex_buffer(0, self.instances.slice(..));
            for batch in sheet {
                edges.draw(0..4, batch.edges.clone());
            }
            drop(edges);

            for batch in sheet {
                let size = [batch.texture.width(), batch.texture.height()];
                let cell_layout = &self.cell_layout;
                let cell_group = self.sizes.entry(size).or_insert_with(|| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: cell_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: size_uniform(size).as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&sums),
                            },
                        ],
                    })
                });
                // The image keeps the masks it has: only the new ones' rects are drawn.
                let image = batch.texture.create_view(&super::base_level());
                let mut cells = pass(encoder, "femtovg coverage cells", &image, wgpu::LoadOp::Load);
                cells.set_pipeline(&self.cell_pipeline);
                cells.set_bind_group(0, &*cell_group, &[]);
                cells.set_vertex_buffer(0, self.instances.slice(..));
                cells.draw(0..4, batch.cells.clone());
            }
        }
        self.batches = batches;
        self.batches.clear();
        self.staged.clear();
    }
}
