//! Build one indexed surface draw while preserving triangle order and flat atom ownership.
//! The first corner retains its owner pair. The other corners may share position and normal.

use crate::shader_source::SURFACE_INDEX_WGSL;
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

/// Vertex and index buffers drawn together in one indexed draw.
pub(crate) struct PackedSurface {
    pub(crate) vertices: wgpu::Buffer,
    pub(crate) indices: wgpu::Buffer,
    pub(crate) index_count: u32,
}

/// Device pipelines shared by all surfaces built by this renderer.
struct ExactIndexPipelines {
    rebase: wgpu::ComputePipeline,
    stream_prepare: wgpu::ComputePipeline,
    stream_clear: wgpu::ComputePipeline,
    stream_provoking: wgpu::ComputePipeline,
    stream_others: wgpu::ComputePipeline,
    stream_resolve: wgpu::ComputePipeline,
    layout: wgpu::BindGroupLayout,
}

impl ExactIndexPipelines {
    fn new(device: &wgpu::Device) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("patinae.surface.exact_index"),
            source: wgpu::ShaderSource::Wgsl(SURFACE_INDEX_WGSL.into()),
        });
        let entry = |binding: u32, ty: wgpu::BufferBindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::COMPUTE,
            ty: wgpu::BindingType::Buffer {
                ty,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let rw = wgpu::BufferBindingType::Storage { read_only: false };
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("patinae.surface.exact_index.bgl"),
            entries: &[
                entry(0, wgpu::BufferBindingType::Uniform),
                entry(1, wgpu::BufferBindingType::Storage { read_only: true }),
                entry(2, rw),
                entry(3, rw),
                entry(4, rw),
                entry(5, rw),
                entry(6, rw),
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("patinae.surface.exact_index.pl"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let make = |entry_point: &str| {
            device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label: Some("patinae.surface.exact_index"),
                layout: Some(&pipeline_layout),
                module: &module,
                entry_point: Some(entry_point),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                cache: None,
            })
        };
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("surface.rebase"),
            source: wgpu::ShaderSource::Wgsl(
                crate::shader_source::SURFACE_INDEX_REBASE_WGSL.into(),
            ),
        });
        let rebase = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("surface.rebase"),
            layout: None,
            module: &shader,
            entry_point: Some("rebase"),
            compilation_options: Default::default(),
            cache: None,
        });
        let prep_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("surface.stream.prepare"),
            source: wgpu::ShaderSource::Wgsl(
                crate::shader_source::SURFACE_INDEX_PREPARE_WGSL.into(),
            ),
        });
        let stream_prepare = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("surface.stream.prepare"),
            layout: None,
            module: &prep_shader,
            entry_point: Some("prepare"),
            compilation_options: Default::default(),
            cache: None,
        });
        Self {
            rebase,
            stream_prepare,
            stream_clear: make("stream_clear"),
            stream_provoking: make("stream_provoking"),
            stream_others: make("stream_others"),
            stream_resolve: make("stream_resolve"),
            layout,
        }
    }
}

/// Shared by the surfaces on this device. Small surfaces never compile the index kernels.
#[derive(Default)]
pub(crate) struct SurfaceIndexCompute {
    pipelines: OnceLock<ExactIndexPipelines>,
}

pub(crate) struct TileStream {
    pub(crate) flat: wgpu::Buffer,
    params: wgpu::Buffer,
    args: wgpu::Buffer,
    work: wgpu::Buffer,
    tables: wgpu::Buffer,
}

impl TileStream {
    /// Flat MC output, one representative ID per corner, two hash tables, and dispatch metadata.
    pub(crate) fn scratch_bytes(limit: u32) -> u64 {
        u64::from(limit) * (crate::representations::mesh::StdVertex::SIZE + 4)
            + Self::table_bytes(limit)
            + 32
            + 24
    }

    fn table_bytes(limit: u32) -> u64 {
        u64::from(limit.max(8).next_power_of_two()) * 8
    }

    pub(crate) fn new(device: &wgpu::Device, limit: u32) -> Self {
        let buffer = |label, bytes, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes,
                usage,
                mapped_at_creation: false,
            })
        };
        let storage = wgpu::BufferUsages::STORAGE;
        Self {
            flat: crate::compute::surface_mc::create_vertex_buffer(device, limit),
            params: buffer(
                "surface.stream.params",
                32,
                storage | wgpu::BufferUsages::UNIFORM,
            ),
            args: buffer(
                "surface.stream.args",
                24,
                storage | wgpu::BufferUsages::INDIRECT,
            ),
            work: buffer("surface.stream.ids", u64::from(limit) * 4, storage),
            tables: buffer("surface.stream.tables", Self::table_bytes(limit), storage),
        }
    }
}

impl SurfaceIndexCompute {
    pub(crate) fn stream(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &TileStream,
        count: &wgpu::Buffer,
        vertices: &wgpu::Buffer,
        indices: &wgpu::Buffer,
    ) {
        let pipes = self
            .pipelines
            .get_or_init(|| ExactIndexPipelines::new(device));
        let group = |layout: &wgpu::BindGroupLayout, buffers: &[&wgpu::Buffer]| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("surface.stream"),
                layout,
                entries: &buffers
                    .iter()
                    .enumerate()
                    .map(|(i, b)| wgpu::BindGroupEntry {
                        binding: i as u32,
                        resource: b.as_entire_binding(),
                    })
                    .collect::<Vec<_>>(),
            })
        };
        let prep = group(
            &pipes.stream_prepare.get_bind_group_layout(0),
            &[count, &scratch.params, &scratch.args],
        );
        let bg = group(
            &pipes.layout,
            &[
                &scratch.params,
                &scratch.flat,
                &scratch.tables,
                &scratch.work,
                count,
                vertices,
                indices,
            ],
        );
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipes.stream_prepare);
            pass.set_bind_group(0, &prep, &[]);
            pass.dispatch_workgroups(1, 1, 1);
        }
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_bind_group(0, &bg, &[]);
        for (pipeline, offset) in [
            (&pipes.stream_clear, 12),
            (&pipes.stream_provoking, 0),
            (&pipes.stream_others, 12),
            (&pipes.stream_resolve, 12),
        ] {
            pass.set_pipeline(pipeline);
            pass.dispatch_workgroups_indirect(&scratch.args, offset);
        }
    }

    pub(crate) fn rebase_tile(
        &self,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        indices: &wgpu::Buffer,
        base: u32,
        n: u32,
    ) {
        if base == 0 || n == 0 {
            return;
        }
        let pipeline = &self
            .pipelines
            .get_or_init(|| ExactIndexPipelines::new(device))
            .rebase;
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("surface.vertex_base"),
            contents: bytemuck::bytes_of(&base),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("surface.rebase"),
            layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: params.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: indices.as_entire_binding(),
                },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.dispatch_workgroups(n.div_ceil(256), 1, 1);
    }
}

#[test]
#[ignore = "requires a GPU for streamed surface indexing and readback"]
fn gpu_streamed_index_preserves_triangle_corners_and_owners() {
    use crate::compute::{read_words, readback_buffer};
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("GPU adapter required; do not silently skip");
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: crate::required_device_limits(&adapter.limits())
                .expect("GPU must support renderer compute requirements"),
            ..Default::default()
        }),
    )
    .unwrap();
    // Strips where every point is shared by triangles of different owner pairs, both as a
    // non-provoking corner and as the provoking corner of two triangles. Corners 1/2 may share
    // vertices across owners; corner 0 must keep its own owner pair.
    let bits = |i: u32| (i as f32 * 0.37).to_bits();
    let make_tile = |tile: u32, strips: u32| -> Vec<[u32; 6]> {
        let mut out = Vec::new();
        for t in 0..strips {
            let triangles = [
                ([t, t + 1, t + 2], [t % 5, (t + 1) % 5]),
                ([t, t + 2, t + 1], [(t + 2) % 5, (t + 3) % 5]),
            ];
            for (corners, owner) in triangles {
                for corner in corners {
                    out.push([
                        bits(corner),
                        bits(corner % 7),
                        bits(tile),
                        0x3c00_1234 + corner % 3,
                        owner[0],
                        owner[1],
                    ]);
                }
            }
        }
        out
    };
    let flats = [
        make_tile(0, 4001),
        make_tile(1, 0),
        make_tile(2, 1234),
        make_tile(3, 7),
    ];
    let capacity = flats.iter().map(Vec::len).max().unwrap() as u32;
    let scratch = TileStream::new(&device, capacity);
    let streams = SurfaceIndexCompute::default();
    let vertices = crate::compute::surface_mc::create_vertex_buffer(&device, capacity);
    let indices = device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(capacity) * 4,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let count = crate::compute::surface_mc::create_counter_buffer(&device);
    for flat in flats {
        let n = flat.len();
        if n > 0 {
            queue.write_buffer(&scratch.flat, 0, bytemuck::cast_slice(&flat));
        }
        queue.write_buffer(&count, 0, bytemuck::cast_slice(&[n as u32, 0, 0, 0, 0]));
        let result = readback_buffer(&device, "surface index parity", 1 + n * 7);
        let mut encoder = device.create_command_encoder(&Default::default());
        streams.stream(&device, &mut encoder, &scratch, &count, &vertices, &indices);
        let base = 13;
        streams.rebase_tile(&device, &mut encoder, &indices, base, n as u32);
        encoder.copy_buffer_to_buffer(&count, 8, &result, 0, 4);
        if n > 0 {
            let bytes = n as u64 * 4;
            encoder.copy_buffer_to_buffer(&indices, 0, &result, 4, bytes);
            encoder.copy_buffer_to_buffer(&vertices, 0, &result, 4 + bytes, 6 * bytes);
        }
        queue.submit([encoder.finish()]);
        let words = read_words(&device, &result).unwrap();
        let unique = words[0];
        let (indices, compact) = words[1..].split_at(n);
        let expected = flat
            .iter()
            .step_by(3)
            .collect::<std::collections::HashSet<_>>();
        let provoking_keys: std::collections::HashSet<_> =
            expected.iter().map(|v| &v[..4]).collect();
        let other_keys: std::collections::HashSet<_> = flat
            .iter()
            .map(|v| &v[..4])
            .filter(|key| !provoking_keys.contains(key))
            .collect();
        assert_eq!(unique as usize, expected.len() + other_keys.len());
        for (corner, (source, &index)) in flat.iter().zip(indices).enumerate() {
            assert!((base..base + unique).contains(&index));
            let offset = (index - base) as usize * 6;
            let fields = if corner % 3 == 0 { 6 } else { 4 };
            assert_eq!(source[..fields], compact[offset..offset + fields]);
        }
    }
}
