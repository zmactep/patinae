//! Build one indexed surface draw while preserving triangle order and flat atom ownership.
//! The first corner retains its owner pair. The other corners may share position and normal.

use super::{read_words, readback_buffer, split_1d_dispatch};
use crate::representations::mesh::StdVertex;
use crate::shader_source::SURFACE_INDEX_WGSL;
use std::sync::OnceLock;
use wgpu::util::DeviceExt;

/// Minimum number of real triangles for the packed exact index.
///
/// Below this the per-tile flat draw is already cheap; the index pipelines, hash tables and
/// the extra readback would cost more than they save.
const MIN_INDEXED_TRIANGLES: u64 = 1_000_000;

/// Workgroup size of every kernel in `surface_index.wgsl`.
const WORKGROUP: u32 = 256;

/// Storage buffers bound by the index kernels (flat, tables, work, counters, outputs).
const INDEX_STORAGE_BINDINGS: u32 = 6;

/// Reports whether exact tiles justify and fit the packed exact index.
///
/// Checked before the index pipelines and scratch buffers are created: enough real
/// triangles, `u32` indices, and adapter limits for every scratch buffer, binding and dispatch
/// whose size is known before counting. The packed vertex buffer is checked again once its
/// exact size is measured.
fn indexing_worthwhile(
    limits: &wgpu::Limits,
    tile_corners: impl ExactSizeIterator<Item = u32>,
) -> bool {
    let tile_count = tile_corners.len();
    let (corners, max_corners) =
        tile_corners.fold((0u64, 0), |(sum, max), n| (sum + u64::from(n), max.max(n)));
    let binding = limits
        .max_storage_buffer_binding_size
        .min(limits.max_buffer_size);
    let alignment = u64::from(limits.min_storage_buffer_offset_alignment);
    // Hash tables hold two power-of-two tables of at least twice the tile corners.
    let table_bytes = table_size(max_corners) * 8;
    let (columns, rows) = split_1d_dispatch(max_corners.div_ceil(WORKGROUP));
    let max_corners = u64::from(max_corners);
    corners / 3 >= MIN_INDEXED_TRIANGLES
        && limits.max_compute_invocations_per_workgroup >= WORKGROUP
        && limits.max_compute_workgroup_size_x >= WORKGROUP
        && limits.max_compute_workgroups_per_dimension >= columns.max(rows)
        && tile_count as u64 * 8 <= binding
        && u32::try_from(corners).is_ok()
        && corners * 4 <= limits.max_buffer_size
        && limits.max_storage_buffers_per_shader_stage >= INDEX_STORAGE_BINDINGS
        && max_corners * StdVertex::SIZE <= binding
        && max_corners * 8 <= binding
        && table_bytes <= binding
        && max_corners * 4 + alignment <= binding
}

/// Placement of one tile inside the packed vertex and index buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackedTile {
    /// Ordinal of the tile in the flat tile list, empty tiles included.
    slot: usize,
    /// Flat vertices (corners) of the tile; also its number of indices.
    corners: u32,
    /// Exact vertices of the tile.
    vertices: u32,
    /// First vertex inside the packed vertex buffer.
    vertex_base: u32,
    /// First index inside the packed index buffer.
    index_base: u32,
}

/// Contiguous packed layout of all non-empty tiles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct PackedLayout {
    tiles: Vec<PackedTile>,
    vertex_count: u32,
    index_count: u32,
}

/// Lays tiles out back to back; `None` when a total does not fit `u32` indices.
///
/// `tiles[slot]` holds `(corners, vertices)` of every tile; empty tiles take no space but keep
/// their slot.
fn packed_layout(tiles: impl IntoIterator<Item = (u32, u32)>) -> Option<PackedLayout> {
    let mut layout = PackedLayout::default();
    for (slot, (corners, vertices)) in tiles.into_iter().enumerate() {
        if corners == 0 {
            continue;
        }
        layout.tiles.push(PackedTile {
            slot,
            corners,
            vertices,
            vertex_base: layout.vertex_count,
            index_base: layout.index_count,
        });
        layout.vertex_count = layout.vertex_count.checked_add(vertices)?;
        layout.index_count = layout.index_count.checked_add(corners)?;
    }
    Some(layout)
}

/// Storage binding that starts at an aligned offset at or below `first_byte`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AlignedRange {
    offset: u64,
    size: u64,
    /// Words between `offset` and `first_byte`.
    prefix_words: u32,
}

fn aligned_range(first_byte: u64, bytes: u64, alignment: u64) -> AlignedRange {
    let offset = first_byte / alignment * alignment;
    AlignedRange {
        offset,
        size: first_byte + bytes - offset,
        prefix_words: u32::try_from((first_byte - offset) / 4).expect("prefix below the alignment"),
    }
}

/// The packed exact surface: one vertex buffer, one index buffer, one draw.
pub(crate) struct PackedSurface {
    pub(crate) vertices: wgpu::Buffer,
    pub(crate) indices: wgpu::Buffer,
    pub(crate) index_count: u32,
}

/// Device pipelines shared by all surfaces built by this renderer.
struct ExactIndexPipelines {
    layout: wgpu::BindGroupLayout,
    provoking: wgpu::ComputePipeline,
    others: wgpu::ComputePipeline,
    count: wgpu::ComputePipeline,
    compact: wgpu::ComputePipeline,
    indices: wgpu::ComputePipeline,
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
        Self {
            provoking: make("provoking"),
            others: make("others"),
            count: make("count"),
            compact: make("compact"),
            indices: make("indices"),
            layout,
        }
    }
}

fn table_size(corners: u32) -> u64 {
    (2 * u64::from(corners.max(8))).next_power_of_two()
}

fn dispatch(pass: &mut wgpu::ComputePass<'_>, items: u32) {
    let (x, y) = split_1d_dispatch(items.div_ceil(WORKGROUP));
    pass.dispatch_workgroups(x, y, 1);
}

struct IndexScratch {
    tables: wgpu::Buffer,
    work: wgpu::Buffer,
    counters: wgpu::Buffer,
    unused: wgpu::Buffer,
}

impl IndexScratch {
    fn new(device: &wgpu::Device, max_corners: u32, tiles: usize) -> Self {
        let storage = |label, bytes: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes.max(16),
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::COPY_DST
                    | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        };
        Self {
            tables: storage(
                "patinae.surface.exact_index.tables",
                table_size(max_corners) * 8,
            ),
            work: storage(
                "patinae.surface.exact_index.work",
                u64::from(max_corners) * 8,
            ),
            counters: storage("patinae.surface.exact_index.counters", tiles as u64 * 8),
            unused: storage("patinae.surface.exact_index.unused", 16),
        }
    }
}

#[derive(Clone, Copy)]
enum Pass {
    /// Measure the exact vertex count of a tile.
    Count,
    /// Write vertices and indices of a tile.
    Write,
}

struct TileBinding<'a> {
    flat: &'a wgpu::Buffer,
    corners: u32,
    tile: u32,
    vertex_base: u32,
    vertex_prefix: u32,
    index_prefix: u32,
    out_vertices: wgpu::BufferBinding<'a>,
    out_indices: wgpu::BufferBinding<'a>,
}

fn record_tile(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipes: &ExactIndexPipelines,
    scratch: &IndexScratch,
    tile: TileBinding<'_>,
    pass_kind: Pass,
) {
    let mask =
        u32::try_from(table_size(tile.corners) - 1).expect("tile hash table fits the binding");
    encoder.clear_buffer(&scratch.tables, 0, Some(u64::from(mask + 1) * 8));
    let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("patinae.surface.exact_index.params"),
        contents: bytemuck::cast_slice(&[
            tile.corners,
            mask,
            tile.tile,
            tile.vertex_base,
            tile.vertex_prefix,
            tile.index_prefix,
            0,
            0,
        ]),
        usage: wgpu::BufferUsages::UNIFORM,
    });
    let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("patinae.surface.exact_index.bg"),
        layout: &pipes.layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: params.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: tile.flat.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: scratch.tables.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: scratch.work.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: scratch.counters.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::Buffer(tile.out_vertices),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Buffer(tile.out_indices),
            },
        ],
    });
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some("patinae.surface.exact_index"),
        timestamp_writes: None,
    });
    pass.set_bind_group(0, &bind_group, &[]);
    pass.set_pipeline(&pipes.provoking);
    dispatch(&mut pass, tile.corners / 3);
    pass.set_pipeline(&pipes.others);
    dispatch(&mut pass, tile.corners);
    match pass_kind {
        Pass::Count => {
            pass.set_pipeline(&pipes.count);
            dispatch(&mut pass, tile.corners);
        }
        Pass::Write => {
            pass.set_pipeline(&pipes.compact);
            dispatch(&mut pass, tile.corners);
            pass.set_pipeline(&pipes.indices);
            dispatch(&mut pass, tile.corners);
        }
    }
}

/// Records pass A for every tile and returns the exact vertex count per tile; `None` on failure.
fn count_vertices(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipes: &ExactIndexPipelines,
    scratch: &IndexScratch,
    tiles: &[(&wgpu::Buffer, u32)],
) -> Option<Vec<u32>> {
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.clear_buffer(&scratch.counters, 0, None);
    for (slot, &(flat, corners)) in tiles.iter().enumerate() {
        if corners == 0 {
            continue;
        }
        let tile = TileBinding {
            flat,
            corners,
            tile: u32::try_from(slot).ok()?,
            vertex_base: 0,
            vertex_prefix: 0,
            index_prefix: 0,
            out_vertices: scratch.unused.as_entire_buffer_binding(),
            out_indices: scratch.unused.as_entire_buffer_binding(),
        };
        record_tile(device, &mut encoder, pipes, scratch, tile, Pass::Count);
    }
    let staging = readback_buffer(
        device,
        "patinae.surface.exact_index.counts",
        tiles.len() * 2,
    );
    encoder.copy_buffer_to_buffer(&scratch.counters, 0, &staging, 0, tiles.len() as u64 * 8);
    queue.submit([encoder.finish()]);
    let counters = read_words(device, &staging)?;
    Some((0..tiles.len()).map(|slot| counters[2 * slot]).collect())
}

/// Records pass B: vertices and global indices of every tile into the packed `(vertices, indices)`.
fn record_packed_writes(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    pipes: &ExactIndexPipelines,
    scratch: &IndexScratch,
    tiles: &[(&wgpu::Buffer, u32)],
    layout: &PackedLayout,
    (vertices, indices): (&wgpu::Buffer, &wgpu::Buffer),
) {
    let alignment = u64::from(device.limits().min_storage_buffer_offset_alignment);
    for placed in &layout.tiles {
        let v = aligned_range(
            u64::from(placed.vertex_base) * StdVertex::SIZE,
            u64::from(placed.vertices) * StdVertex::SIZE,
            alignment,
        );
        let i = aligned_range(
            u64::from(placed.index_base) * 4,
            u64::from(placed.corners) * 4,
            alignment,
        );
        let tile = TileBinding {
            flat: tiles[placed.slot].0,
            corners: placed.corners,
            tile: u32::try_from(placed.slot).expect("tile slots fit u32"),
            vertex_base: placed.vertex_base,
            vertex_prefix: v.prefix_words,
            index_prefix: i.prefix_words,
            out_vertices: wgpu::BufferBinding {
                buffer: vertices,
                offset: v.offset,
                size: wgpu::BufferSize::new(v.size),
            },
            out_indices: wgpu::BufferBinding {
                buffer: indices,
                offset: i.offset,
                size: wgpu::BufferSize::new(i.size),
            },
        };
        record_tile(device, encoder, pipes, scratch, tile, Pass::Write);
    }
}

/// Shared by the surfaces on this device. Small surfaces never compile the index kernels.
#[derive(Default)]
pub(crate) struct SurfaceIndexCompute {
    pipelines: OnceLock<ExactIndexPipelines>,
}

impl SurfaceIndexCompute {
    /// Count vertices in a dedicated submission, then record the packed output in draw order.
    pub(crate) fn build(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        tiles: &[(&wgpu::Buffer, u32)],
    ) -> Option<PackedSurface> {
        if !indexing_worthwhile(&device.limits(), tiles.iter().map(|tile| tile.1)) {
            return None;
        }
        let pipes = self
            .pipelines
            .get_or_init(|| ExactIndexPipelines::new(device));
        let max_corners = tiles.iter().map(|t| t.1).max().filter(|&n| n > 0)?;
        let scratch = IndexScratch::new(device, max_corners, tiles.len());
        let vertex_counts = count_vertices(device, queue, pipes, &scratch, tiles)?;
        let layout = packed_layout(tiles.iter().map(|t| t.1).zip(vertex_counts))?;
        let limits = device.limits();
        let alignment = u64::from(limits.min_storage_buffer_offset_alignment);
        let vertex_bytes = u64::from(layout.vertex_count) * StdVertex::SIZE;
        let index_bytes = u64::from(layout.index_count) * 4;
        let bindings_fit = layout.tiles.iter().all(|t| {
            // An aligned-down binding covers at most `alignment` extra bytes before the tile.
            u64::from(t.vertices) * StdVertex::SIZE + alignment
                <= limits.max_storage_buffer_binding_size
                && u64::from(t.corners) * 4 + alignment <= limits.max_storage_buffer_binding_size
        });
        if vertex_bytes > limits.max_buffer_size
            || index_bytes > limits.max_buffer_size
            || !bindings_fit
        {
            return None;
        }
        let vertices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.surface.packed_vertices"),
            size: vertex_bytes.max(StdVertex::SIZE),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let indices = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.surface.packed_indices"),
            size: index_bytes.max(4),
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        record_packed_writes(
            device,
            encoder,
            pipes,
            &scratch,
            tiles,
            &layout,
            (&vertices, &indices),
        );
        Some(PackedSurface {
            vertices,
            indices,
            index_count: layout.index_count,
        })
    }
}

#[test]
fn packed_layout_is_contiguous_and_rejects_u32_overflow() {
    let tiles = [(30, 11), (0, 0), (3, 3), (600, 200)];
    let layout = packed_layout(tiles).expect("small layout fits");
    let slots: Vec<usize> = layout.tiles.iter().map(|t| t.slot).collect();
    assert_eq!(
        slots,
        [0, 2, 3],
        "the empty middle tile keeps its slot and takes no space"
    );
    assert_eq!((layout.vertex_count, layout.index_count), (214, 633));
    assert_eq!(
        (layout.tiles[2].vertex_base, layout.tiles[2].index_base),
        (14, 33)
    );
    let huge = [(u32::MAX - 2, 1), (3, 1)];
    assert_eq!(
        packed_layout(huge),
        None,
        "indices beyond u32 keep the flat draw"
    );
}

#[test]
fn aligned_ranges_start_aligned_and_cover_the_tile() {
    for (first, bytes) in [(0u64, 24u64), (264, 72), (1000, 4), (768, 768)] {
        let range = aligned_range(first, bytes, 256);
        assert_eq!(range.offset % 256, 0);
        assert!(range.offset <= first);
        assert_eq!(range.offset + u64::from(range.prefix_words) * 4, first);
        assert_eq!(range.offset + range.size, first + bytes);
    }
}

#[test]
fn index_requires_enough_triangles_and_storage() {
    let limits = wgpu::Limits::default();
    let tile = |triangles: u64| u32::try_from(triangles * 3).unwrap();
    assert!(!indexing_worthwhile(
        &limits,
        [tile(MIN_INDEXED_TRIANGLES - 1)].into_iter()
    ));
    assert!(indexing_worthwhile(
        &limits,
        [tile(MIN_INDEXED_TRIANGLES / 2); 2].into_iter()
    ));
    let mut small = limits.clone();
    small.max_storage_buffer_binding_size = 1 << 20;
    assert!(
        !indexing_worthwhile(&small, [tile(MIN_INDEXED_TRIANGLES)].into_iter()),
        "tile bindings must fit"
    );
}

#[test]
#[ignore = "requires real GPU"]
fn gpu_packed_exact_index_reproduces_every_flat_corner() {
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
    // vertices across owners; corner 0 must keep its own owner pair. Tile sizes are chosen so
    // tile bases are not aligned and the prefix path is exercised.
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
    let buffers: Vec<wgpu::Buffer> = flats
        .iter()
        .map(|f| {
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: if f.is_empty() {
                    &[0u8; 24]
                } else {
                    bytemuck::cast_slice(f)
                },
                usage: wgpu::BufferUsages::STORAGE,
            })
        })
        .collect();
    let tiles: Vec<_> = buffers
        .iter()
        .zip(&flats)
        .map(|(b, f)| (b, f.len() as u32))
        .collect();
    let pipes = ExactIndexPipelines::new(&device);
    let max_corners = tiles.iter().map(|t| t.1).max().unwrap();
    let scratch = IndexScratch::new(&device, max_corners, tiles.len());
    let counts = count_vertices(&device, &queue, &pipes, &scratch, &tiles).expect("count readback");
    let layout = packed_layout(tiles.iter().map(|t| t.1).zip(counts)).unwrap();
    let readable = |bytes: u64, usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: bytes.max(4),
            usage: usage | wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
    };
    let vertex_bytes = u64::from(layout.vertex_count) * 24;
    let index_bytes = u64::from(layout.index_count) * 4;
    let vertices = readable(vertex_bytes, wgpu::BufferUsages::VERTEX);
    let indices = readable(index_bytes, wgpu::BufferUsages::INDEX);
    let mut encoder = device.create_command_encoder(&Default::default());
    record_packed_writes(
        &device,
        &mut encoder,
        &pipes,
        &scratch,
        &tiles,
        &layout,
        (&vertices, &indices),
    );
    let v_stage = readback_buffer(&device, "test.v", (vertex_bytes / 4) as usize);
    let i_stage = readback_buffer(&device, "test.i", layout.index_count as usize);
    encoder.copy_buffer_to_buffer(&vertices, 0, &v_stage, 0, vertex_bytes);
    encoder.copy_buffer_to_buffer(&indices, 0, &i_stage, 0, index_bytes);
    queue.submit([encoder.finish()]);
    let packed_vertices: Vec<[u32; 6]> = read_words(&device, &v_stage)
        .unwrap()
        .as_chunks::<6>()
        .0
        .to_vec();
    let packed_indices = read_words(&device, &i_stage).unwrap();
    let slots: Vec<usize> = layout.tiles.iter().map(|t| t.slot).collect();
    assert_eq!(
        slots,
        [0, 2, 3],
        "the empty middle tile keeps its slot and takes no space"
    );
    assert_eq!(packed_indices.len() as u32, layout.index_count);
    for placed in &layout.tiles {
        let flat = &flats[placed.slot];
        let first = placed.vertex_base as usize;
        let end = (placed.vertex_base + placed.vertices) as usize;
        for (k, corner) in flat.iter().enumerate() {
            let index = packed_indices[placed.index_base as usize + k] as usize;
            assert!(
                (first..end).contains(&index),
                "corner {k} of {:?} stays inside its tile",
                placed.slot
            );
            assert_eq!(
                &packed_vertices[index][..4],
                &corner[..4],
                "position and normal of corner {k}"
            );
            if k % 3 == 0 {
                assert_eq!(
                    &packed_vertices[index], corner,
                    "provoking corner {k} keeps its owner pair"
                );
            }
        }
        if placed.corners > 30 {
            assert!(
                placed.vertices < placed.corners,
                "tile {:?} shares vertices",
                placed.slot
            );
        }
    }
}
