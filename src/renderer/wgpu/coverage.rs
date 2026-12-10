//! `CommandType::CoverageMasks` on the GPU: a frame's masks for one image are
//! two passes, however many they are. The first draws every edge as one
//! instance into a float target, adding the signed area it sweeps; the second
//! draws every mask's rect into the image, folding the sums by the fill rule.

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
const SUMS_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R16Float;

#[derive(Debug)]
pub(super) struct CoveragePass {
    edge_pipeline: wgpu::RenderPipeline,
    cell_pipeline: wgpu::RenderPipeline,
    edge_layout: wgpu::BindGroupLayout,
    cell_layout: wgpu::BindGroupLayout,
    instances: wgpu::Buffer,
    /// The float target, as large as the largest image written so far.
    sums: Option<wgpu::Texture>,
    /// The size uniform and the bind groups of an image size.
    sizes: HashMap<[u32; 2], (wgpu::BindGroup, wgpu::BindGroup)>,
    staged: Vec<Instance>,
}

/// The instances of one image's masks: its edges, then its cells.
pub(super) struct Batch {
    pub(super) texture: wgpu::Texture,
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
        Self {
            edge_pipeline,
            cell_pipeline,
            edge_layout,
            cell_layout,
            instances: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("femtovg coverage instances"),
                size: 4096,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            sums: None,
            sizes: HashMap::new(),
            staged: Vec::new(),
        }
    }

    /// Adds one image's masks to the frame's instances.
    pub(super) fn stage(&mut self, texture: wgpu::Texture, masks: &CoverageMasks) -> Batch {
        let first = self.staged.len() as u32;
        for cell in &masks.cells {
            let (start, count) = cell.edges;
            let edges = &masks.edges[start as usize..(start + count) as usize];
            self.staged
                .extend(edges.iter().map(|&edge| Instance { edge, rect: cell.rect }));
        }
        let cells = self.staged.len() as u32;
        self.staged.extend(masks.cells.iter().map(|cell| Instance {
            edge: [f32::from(u8::from(cell.fill_rule == FillRule::EvenOdd)), 0.0, 0.0, 0.0],
            rect: cell.rect,
        }));
        Batch {
            texture,
            edges: first..cells,
            cells: cells..self.staged.len() as u32,
        }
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

    /// Encodes the two passes of each batch and forgets the staged instances.
    pub(super) fn encode(&mut self, device: &wgpu::Device, encoder: &mut wgpu::CommandEncoder, batches: &[Batch]) {
        let most = batches.iter().fold([0, 0], |most: [u32; 2], batch| {
            [most[0].max(batch.texture.width()), most[1].max(batch.texture.height())]
        });
        if self
            .sums
            .as_ref()
            .is_none_or(|sums| sums.width() < most[0] || sums.height() < most[1])
        {
            self.sums = Some(device.create_texture(&wgpu::TextureDescriptor {
                label: Some("femtovg coverage sums"),
                size: wgpu::Extent3d {
                    width: most[0],
                    height: most[1],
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
        for batch in batches {
            let size = [batch.texture.width(), batch.texture.height()];
            let (edge_layout, cell_layout) = (&self.edge_layout, &self.cell_layout);
            let (edge_group, cell_group) = self.sizes.entry(size).or_insert_with(|| {
                use wgpu::util::DeviceExt;
                let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("femtovg coverage image size"),
                    contents: bytemuck::cast_slice(&[size[0] as f32, size[1] as f32, 0.0, 0.0]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                let size_entry = wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform.as_entire_binding(),
                };
                (
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: edge_layout,
                        entries: std::slice::from_ref(&size_entry),
                    }),
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: cell_layout,
                        entries: &[
                            size_entry.clone(),
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&sums),
                            },
                        ],
                    }),
                )
            });
            // The sums start from zero each time, which a tiler does without loading a texel.
            let mut edges = pass(
                encoder,
                "femtovg coverage edges",
                &sums,
                wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
            );
            edges.set_viewport(0.0, 0.0, size[0] as f32, size[1] as f32, 0.0, 1.0);
            edges.set_pipeline(&self.edge_pipeline);
            edges.set_bind_group(0, &*edge_group, &[]);
            edges.set_vertex_buffer(0, self.instances.slice(..));
            edges.draw(0..4, batch.edges.clone());
            drop(edges);

            // The image keeps the masks it has: only the new ones' rects are drawn.
            let image = batch.texture.create_view(&super::base_level());
            let mut cells = pass(encoder, "femtovg coverage cells", &image, wgpu::LoadOp::Load);
            cells.set_pipeline(&self.cell_pipeline);
            cells.set_bind_group(0, &*cell_group, &[]);
            cells.set_vertex_buffer(0, self.instances.slice(..));
            cells.draw(0..4, batch.cells.clone());
        }
        self.staged.clear();
    }
}
