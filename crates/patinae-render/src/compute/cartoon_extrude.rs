//! Run-aware cartoon extrusion compute pipeline.
//!
//! Inputs (uploaded by `CartoonRep::build`):
//!   - `ExtrudePoints[]`   storage : per-sample `(position, atom_idx,
//!                                  orientation)` produced by `tessellation`
//!   - `RunDescriptor[]`   storage : per-run `(car_type, sample range,
//!                                  vertex range, body_end, flags)`
//!   - `ExtrudeParams`     uniform : counts + tube profile `quality`
//!
//! Each invocation writes one triangle corner index. The designated owner of each
//! shared vertex also evaluates its extrusion. Flat geometry uses one vertex per corner.

use bytemuck::{Pod, Zeroable};

use crate::shader_source;

pub const WORKGROUP: u32 = 64;

/// Mirrors `ExtrudeParams` in `cartoon_extrude.wgsl`. 48 B (three 16 B chunks).
///
/// `quality` is the number of segments per tube profile (Loop / Oval). It
/// MUST match `geom.quality` used by `PipelineOutput::append_run` on the
/// CPU side — otherwise the per-vertex `local_vidx → (pair, k)` decode
/// diverges from the slot allocation and the ribbon develops holes.
///
/// The six cross-section fields (`helix_width` .. `arrow_tip_scale`) mirror
/// the values previously baked into `cartoon_extrude.wgsl` as WGSL `const`s.
/// They are populated by `CartoonRep::build` from `GeomSettings`, which
/// itself reads user-configurable `cartoon_oval_width` /
/// `cartoon_oval_length` / `cartoon_rect_width` / `cartoon_rect_length` /
/// `cartoon_loop_radius` / `cartoon_arrow_tip_scale` settings.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ExtrudeParams {
    pub n_runs: u32,
    pub corner_count: u32,
    pub compact_backbone_count: u32,
    pub quality: u32,
    /// Helix oval **narrow** half-axis (along the normal).
    pub helix_width: f32,
    /// Helix oval **wide** half-axis (along the binormal / helix axis).
    pub helix_height: f32,
    /// Sheet rectangle full thickness (halved to obtain the binormal
    /// half-extent in the shader).
    pub sheet_width: f32,
    /// Sheet rectangle wide half-extent (along the normal).
    pub sheet_height: f32,
    /// Loop / coil tube radius (also the uniform-tube radius in Ribbon
    /// mode; the host writes `ribbon_radius` into this slot for Ribbon).
    pub loop_radius: f32,
    /// Multiplier on `sheet_height` for the arrow-head barb width.
    pub arrow_tip_scale: f32,
    /// Exact writable backbone prefix length. The final rounded-up workgroup
    /// must not overwrite CPU-authored nucleotide vertices that follow it.
    pub backbone_vertex_count: u32,
    /// Nonzero when triangle corners address a compact vertex buffer.
    pub indexed: u32,
}

impl ExtrudeParams {
    pub const SIZE: u64 = std::mem::size_of::<Self>() as u64;
}

const _: () = assert!(std::mem::size_of::<ExtrudeParams>() == 48);

/// Mirrors `ExtrudePoint` in `cartoon_extrude.wgsl`. 32 B (vec3 +
/// atom_idx, vec3 + tube_ring).
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct ExtrudePointGpu {
    pub position: [f32; 3],
    pub atom_idx: u32,
    pub orientation: [f32; 3],
    pub tube_ring: u32,
}

impl ExtrudePointGpu {
    pub const SIZE: u64 = std::mem::size_of::<Self>() as u64;
}

const _: () = assert!(std::mem::size_of::<ExtrudePointGpu>() == 32);

pub struct CartoonExtrudeCompute {
    expand: std::sync::OnceLock<wgpu::ComputePipeline>,
    pub pipeline: wgpu::ComputePipeline,
    pub bind_group_layout: wgpu::BindGroupLayout,
}

impl CartoonExtrudeCompute {
    pub fn new(device: &wgpu::Device) -> Self {
        let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.cartoon_extrude.bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(ExtrudeParams::SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(ExtrudePointGpu::SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        // RunDescriptor = 32 B (8 × u32).
                        min_binding_size: wgpu::BufferSize::new(32),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        // StdVertex = 24 B.
                        min_binding_size: wgpu::BufferSize::new(24),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        // One u32 index per corner.
                        min_binding_size: wgpu::BufferSize::new(4),
                    },
                    count: None,
                },
            ],
        });

        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("patinae.cartoon_extrude.pl"),
            bind_group_layouts: &[Some(&bind_group_layout)],
            immediate_size: 0,
        });

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("patinae.cartoon_extrude.wgsl"),
            source: wgpu::ShaderSource::Wgsl(
                shader_source::expand(shader_source::CARTOON_EXTRUDE_WGSL).into(),
            ),
        });

        let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("patinae.cartoon_extrude.pipeline"),
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some("cs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            cache: None,
        });

        Self {
            expand: Default::default(),
            pipeline,
            bind_group_layout,
        }
    }

    /// Expands a triangle-list range for consumers of the flat geometry format.
    pub(crate) fn expand_range(
        &self,
        ctx: &crate::RenderContext,
        vertices: &wgpu::Buffer,
        indices: &wgpu::Buffer,
        first: u32,
        count: u32,
    ) -> wgpu::Buffer {
        use wgpu::util::DeviceExt;
        let device = &ctx.device;
        let pipeline = self.expand.get_or_init(|| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("patinae.cartoon.expand"),
                source: wgpu::ShaderSource::Wgsl(
                    shader_source::expand(shader_source::CARTOON_EXPAND_WGSL).into(),
                ),
            });
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("patinae.cartoon.expand"),
                layout: None,
                module: &module,
                entry_point: Some("expand"),
                compilation_options: Default::default(),
                cache: None,
            })
        });
        let output = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.export_corners"),
            size: u64::from(count) * crate::representations::mesh::StdVertex::SIZE,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let offset = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("patinae.cartoon.export_offset"),
            contents: bytemuck::bytes_of(&first),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let buffers = [vertices, indices, &output, &offset];
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("patinae.cartoon.export"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &std::array::from_fn::<_, 4, _>(|i| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: buffers[i].as_entire_binding(),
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

    pub fn make_bind_group(
        &self,
        device: &wgpu::Device,
        params_buf: &wgpu::Buffer,
        extrude_points_buf: &wgpu::Buffer,
        runs_buf: &wgpu::Buffer,
        vertex_buf: &wgpu::Buffer,
        index_buf: &wgpu::Buffer,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("patinae.cartoon_extrude.bg"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: extrude_points_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: runs_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: vertex_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: index_buf.as_entire_binding(),
                },
            ],
        })
    }

    pub fn dispatch(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        bind_group: &wgpu::BindGroup,
        corner_count: u32,
    ) {
        let groups = corner_count.div_ceil(WORKGROUP);
        let (wg_x, wg_y) = super::split_1d_dispatch(groups);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("patinae.cartoon_extrude.dispatch"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, bind_group, &[]);
        pass.dispatch_workgroups(wg_x, wg_y, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::util::DeviceExt;

    #[test]
    #[ignore = "requires a real GPU; verifies extrusion cannot overwrite nucleotide suffix vertices"]
    fn gpu_rounded_dispatch_preserves_vertices_after_backbone_prefix() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .expect("GPU adapter required; do not silently skip");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let pipeline = CartoonExtrudeCompute::new(&device);
        let prefix = WORKGROUP + 1;
        let params = ExtrudeParams {
            backbone_vertex_count: prefix,
            corner_count: prefix,
            ..ExtrudeParams::zeroed()
        };
        let uniform = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&params),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let input = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: &[0; 32],
            usage: wgpu::BufferUsages::STORAGE,
        });
        // With no runs, every valid prefix invocation writes a degenerate vertex.
        // Rounded lanes must leave the synthetic CPU-owned suffix untouched.
        let sentinel = vec![0x55u8; WORKGROUP as usize * 2 * 24];
        let output = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: &sentinel,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        });
        let index = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 4,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let bind_group =
            pipeline.make_bind_group(&device, &uniform, &input, &input, &output, &index);
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: sentinel.len() as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        pipeline.dispatch(&mut encoder, &bind_group, prefix);
        encoder.copy_buffer_to_buffer(&output, 0, &staging, 0, sentinel.len() as u64);
        queue.submit([encoder.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let mapped = staging
            .slice(..)
            .get_mapped_range()
            .expect("readback range is mapped and has no overlapping views");
        for vertex in mapped[..prefix as usize * 24].as_chunks::<24>().0 {
            assert_ne!(vertex, &[0x55; 24], "prefix lane did not execute");
        }
        assert_eq!(
            &mapped[prefix as usize * 24..],
            &sentinel[prefix as usize * 24..],
            "rounded dispatch corrupted CPU-authored suffix"
        );
    }
}
