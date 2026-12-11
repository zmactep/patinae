//! Expand indexed triangles for consumers of the flat StdVertex format.

use crate::shader_source;

const WORKGROUP: u32 = 64;

#[derive(Default)]
pub(crate) struct TriangleExpand {
    pipeline: std::sync::OnceLock<wgpu::ComputePipeline>,
}

#[repr(C)]
#[derive(Clone, Copy, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct ExpandParams {
    pub first: u32,
    pub vertex_base: u32,
    pub face_owners: u32,
    padding: u32,
}

impl ExpandParams {
    pub(crate) fn for_surface(first: u32, vertex_base: u32) -> Self {
        Self {
            first,
            vertex_base,
            face_owners: 1,
            padding: 0,
        }
    }
}

impl TriangleExpand {
    /// Expands a triangle-list range for consumers of the flat geometry format.
    pub(crate) fn expand_range(
        &self,
        ctx: &crate::RenderContext,
        vertices: &wgpu::Buffer,
        indices: &wgpu::Buffer,
        first: u32,
        count: u32,
    ) -> wgpu::Buffer {
        self.expand_bound_range(
            ctx,
            vertices.as_entire_buffer_binding(),
            indices.as_entire_buffer_binding(),
            ExpandParams {
                first,
                ..Default::default()
            },
            count,
        )
    }

    pub(crate) fn expand_bound_range(
        &self,
        ctx: &crate::RenderContext,
        vertices: wgpu::BufferBinding<'_>,
        indices: wgpu::BufferBinding<'_>,
        parameters: ExpandParams,
        count: u32,
    ) -> wgpu::Buffer {
        use wgpu::util::DeviceExt;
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
            size: u64::from(count) * crate::representations::mesh::StdVertex::SIZE,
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
            vertices,
            indices,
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

/// A draw's vertex data and its optional window of absolute corner indices.
#[derive(Clone, Copy)]
pub(crate) struct TriangleBuffers<'a> {
    pub vertices: &'a wgpu::Buffer,
    pub indexing: Option<IndexWindow<'a>>,
    pub corners: u32,
}

#[derive(Clone, Copy)]
pub(crate) struct IndexWindow<'a> {
    pub buffer: &'a wgpu::Buffer,
    pub first_index: u32,
    pub first_vertex: u32,
    pub vertex_count: u32,
}

impl<'a> TriangleBuffers<'a> {
    pub fn surface_corners(
        self,
        ctx: &crate::RenderContext,
        expand: &TriangleExpand,
    ) -> std::borrow::Cow<'a, wgpu::Buffer> {
        let Some(range) = self.indexing else {
            return std::borrow::Cow::Borrowed(self.vertices);
        };
        let stride = crate::representations::mesh::StdVertex::SIZE;
        let byte_index = u64::from(range.first_index) * 4;
        let alignment = u64::from(ctx.device.limits().min_storage_buffer_offset_alignment);
        let offset = byte_index / alignment * alignment;
        let prefix = (byte_index - offset) / 4;
        let vertices = wgpu::BufferBinding {
            buffer: self.vertices,
            offset: u64::from(range.first_vertex) * stride,
            size: wgpu::BufferSize::new(u64::from(range.vertex_count) * stride),
        };
        let indices = wgpu::BufferBinding {
            buffer: range.buffer,
            offset,
            size: wgpu::BufferSize::new((prefix + u64::from(self.corners)) * 4),
        };
        std::borrow::Cow::Owned(expand.expand_bound_range(
            ctx,
            vertices,
            indices,
            ExpandParams::for_surface(prefix as u32, range.first_vertex),
            self.corners,
        ))
    }
}
