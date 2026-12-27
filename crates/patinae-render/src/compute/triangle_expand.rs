//! Expand indexed primitives for consumers of the flat StdVertex format.

use crate::representations::mesh::{CornerOwners, IndexedDraw, MeshPart, MeshTopology, StdVertex};
use crate::shader_source;
use wgpu::util::DeviceExt;

const WORKGROUP: u32 = 64;

#[derive(Default)]
pub(crate) struct TriangleExpand {
    pipeline: std::sync::OnceLock<wgpu::ComputePipeline>,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ExpandParams {
    first: u32,
    binding_start: u32,
    face_owners: u32,
    base_vertex: i32,
}

/// Start a typed storage binding on both a device boundary and a whole
/// element. The shader subtracts the binding's element base from absolute IDs.
#[derive(Clone, Copy)]
pub(crate) struct StorageWindow {
    base: u32,
    offset: u64,
    pub(crate) size: u64,
}

impl StorageWindow {
    pub(crate) fn new(first: u32, count: u32, stride: u64, alignment: u32) -> Self {
        // Device alignment is a power of two. Only the power-of-two part of
        // the stride contributes to the common factor (8 for StdVertex).
        let step = (alignment >> stride.trailing_zeros()).max(1);
        let base = first / step * step;
        Self {
            base,
            offset: u64::from(base) * stride,
            size: (u64::from(first - base) + u64::from(count)) * stride,
        }
    }

    fn bind(self, buffer: &wgpu::Buffer) -> wgpu::BufferBinding<'_> {
        wgpu::BufferBinding {
            buffer,
            offset: self.offset,
            size: wgpu::BufferSize::new(self.size),
        }
    }
}

impl TriangleExpand {
    /// Expand a whole-primitive subrange relative to this draw.
    pub(crate) fn expand(
        &self,
        ctx: &crate::RenderContext,
        part: MeshPart<'_>,
        window: IndexedDraw,
        first: u32,
        count: u32,
    ) -> wgpu::Buffer {
        let lanes = match part.topology {
            MeshTopology::Triangles => 3,
            MeshTopology::Lines => 2,
        };
        debug_assert!(first.is_multiple_of(lanes) && count.is_multiple_of(lanes) && count > 0);
        let alignment = ctx.device.limits().min_storage_buffer_offset_alignment;
        let vertex_range = StorageWindow::new(
            window.first_vertex,
            window.vertex_count,
            StdVertex::SIZE,
            alignment,
        );
        let first_index = window.first_index + first;
        let index_range = StorageWindow::new(first_index, count, 4, alignment);
        let parameters = ExpandParams {
            first: first_index - index_range.base,
            binding_start: vertex_range.base,
            face_owners: u32::from(matches!(part.owners, CornerOwners::Provoking)),
            base_vertex: window.base_vertex,
        };
        let device = &ctx.device;
        let pipeline = self.pipeline.get_or_init(|| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("patinae.triangle.expand"),
                source: wgpu::ShaderSource::Wgsl(
                    shader_source::expand(shader_source::TRIANGLE_EXPAND_WGSL).into(),
                ),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("patinae.triangle.expand"),
                layout: None,
                module: &module,
                entry_point: Some("expand"),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.triangle.export_corners"),
            size: u64::from(count) * StdVertex::SIZE,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let offset = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("patinae.triangle.export_offset"),
            contents: bytemuck::bytes_of(&parameters),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let buffers = [
            vertex_range.bind(part.vertices),
            index_range.bind(part.indices),
            output.as_entire_buffer_binding(),
            offset.as_entire_buffer_binding(),
        ];
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("patinae.triangle.export"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &std::array::from_fn::<_, 4, _>(|i| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::Buffer(buffers[i].clone()),
            }),
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &bind_group, &[]);
            let (x, y) = super::split_1d_dispatch(count.div_ceil(WORKGROUP));
            pass.dispatch_workgroups(x, y, 1);
        }
        ctx.queue.submit([encoder.finish()]);
        output
    }
}

#[test]
fn typed_storage_windows_cover_the_prefix_and_end_at_the_last_element() {
    for alignment in [1, 4, 16, 32, 256] {
        for stride in [4, StdVertex::SIZE] {
            for first in [0, 1, 13, 31, 32, 33, 63, 64, 65, u32::MAX - 3] {
                let w = StorageWindow::new(first, 3, stride, alignment);
                assert!(w.offset.is_multiple_of(u64::from(alignment)));
                assert_eq!(w.offset, u64::from(w.base) * stride);
                assert!(w.base <= first);
                assert_eq!(w.offset + w.size, u64::from(first + 3) * stride);
                assert!(!(w.offset + stride..=u64::from(first) * stride)
                    .step_by(stride as usize)
                    .any(|byte| byte.is_multiple_of(u64::from(alignment))));
            }
        }
    }
}

#[test]
#[ignore = "requires a GPU; checks typed prefixes and triangle ownership"]
fn gpu_expand_unaligned_subrange_preserves_corner_bits() {
    use crate::compute::{read_words, readback_buffer};
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let ctx =
        crate::RenderContext::new(device.into(), queue.into(), wgpu::TextureFormat::Rgba8Unorm);
    let upload = |words: &[u32]| {
        ctx.device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::cast_slice(words),
                usage: wgpu::BufferUsages::STORAGE,
            })
    };
    let raw: Vec<[u32; 6]> = (0..38)
        .map(|i| [1, 2, i, 4 + i, 100 + i, 200 + i])
        .collect();
    let vertices = upload(bytemuck::cast_slice(&raw));
    let expand = TriangleExpand::default();
    for base_vertex in [0i32, 35, -5] {
        let mut indices = vec![0; 69];
        indices.extend([37, 35, 36].map(|i| (i - base_vertex) as u32));
        let buffer = upload(&indices);
        for owners in [CornerOwners::PerCorner, CornerOwners::Provoking] {
            let window = IndexedDraw {
                first_index: 66,
                index_count: 6,
                base_vertex,
                first_vertex: 35,
                vertex_count: 3,
            };
            let part = MeshPart {
                topology: MeshTopology::Triangles,
                vertices: &vertices,
                indices: &buffer,
                owners,
                draw: crate::representations::mesh::MeshDraw::Direct(window),
            };
            let result = expand.expand(&ctx, part, window, 3, 3);
            let staging = readback_buffer(&ctx.device, "unaligned corners", 18);
            let mut encoder = ctx.device.create_command_encoder(&Default::default());
            encoder.copy_buffer_to_buffer(&result, 0, &staging, 0, result.size());
            ctx.queue.submit([encoder.finish()]);
            let actual = read_words(&ctx.device, &staging).unwrap();
            let mut expected = [raw[37], raw[35], raw[36]];
            if matches!(owners, CornerOwners::Provoking) {
                for corner in &mut expected[1..] {
                    corner[4..].copy_from_slice(&raw[37][4..]);
                }
            }
            assert_eq!(actual.as_slice(), bytemuck::cast_slice::<_, u32>(&expected));
        }
    }
}
