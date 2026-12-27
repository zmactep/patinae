//! Cartoon representation — full GPU rewrite of the orient + extrude flow.
//!
//! ## Architecture
//!
//!   1. CPU `extract_filtered_backbone` extracts retained backbone samples
//!      and initial orientation from the molecule (per `BackboneAtom`).
//!   2. CPU `tessellation::process_segment` runs the orient pipeline
//!      (round_helix → refine_normals → flatten_sheets) +
//!      `cartoon_generate_sample` + run classification → outputs
//!      `(ExtrudePoint[], RunDescriptor[])`.
//!   3. Host uploads ExtrudePoints + RunDescriptors to GPU storage buffers.
//!   4. GPU `cartoon_extrude.wgsl` reads both, branches on
//!      `RunDescriptor.car_type`, emits per-CartoonType geometry into the
//!      vertex-buffer prefix. For cartoons, the CPU appends connected
//!      nucleotide rung + plate geometry to the same buffer.
//!   5. Host draws the combined triangle list using the generated indices.
//!
//! Backbone vertex emission is on GPU. Orient + sample interpolation and the
//! small fixed-size nucleotide accents run on CPU because both are
//! intrinsically residue-local or sequential and small-N (< few hundred
//! residues per typical structure). GPU dispatch remains focused on the
//! high-volume extrusion work.
//!
//! ## SceneStore Integration
//!
//! - Group 2 = `SceneStoreLayout` (scene-wide LUTs, dyn-offset uniform).
//! - Group 3 = `CartoonParams` (per-rep `alpha_mul`).
//! - `CartoonExtrudeCompute` lives on `RenderState` (one pipeline shared
//!   across all CartoonReps); the rep stores buffers + bind group only.
//! - Compute dispatch is unified through `RenderState::dispatch_pending_compute_builds`
//!   like the other reps — `build()` does CPU prep + buffer realloc /
//!   upload and sets `needs_dispatch = true`; the shared encoder records
//!   the actual `cs_main` dispatch.

pub mod backbone;
mod nucleic;
pub mod tessellation;
pub mod utils;

use crate::passes::cartoon_occlusion::{CartoonClusters, CartoonOcclusionPass};

use bytemuck::{Pod, Zeroable};
use patinae_settings::{groups::RibbonSettings, ResolvedSettings};
#[cfg(not(target_arch = "wasm32"))]
use rayon::prelude::*;
use wgpu::util::DeviceExt;

use crate::compute::cartoon_extrude::{CartoonExtrudeCompute, ExtrudeParams, ExtrudePointGpu};
use crate::memory::{buffer_usage, GpuMemoryUsage};
use crate::memory::{RepMemoryEstimate, RepQualityLevel};
use crate::picking::RepKind;
use crate::pipelines::cartoon::{CartoonParams, CartoonParamsLayout};
use crate::render_input::RenderObjectInput;
use crate::representations::cartoon::backbone::{extract_filtered_backbone, BackboneAtom};
use crate::representations::cartoon::nucleic::{
    count_nucleic_residues, prepare_nucleic_geometry, MAX_VERTICES_PER_NUCLEOTIDE,
};
use crate::representations::cartoon::tessellation::{
    from_resolved_settings, process_segment, segments_from_backbone_atoms, BackboneSegment,
    GeomSettings, PipelineOutput, PipelineSettings, RunDescriptor,
};
use crate::representations::mesh::{
    CornerOwners, IndexedDraw, MeshDraw, MeshPart, MeshParts, MeshTopology, StdVertex,
};
use crate::representations::{BuildCtx, Representation};
use patinae_mol::DirtyFlags;

use crate::memory::bytes_to_gib;

#[cfg(not(target_arch = "wasm32"))]
const LARGE_CARTOON_BACKBONE_THRESHOLD: usize = 16_384;
#[cfg(not(target_arch = "wasm32"))]
const LARGE_CARTOON_SEGMENT_THRESHOLD: usize = 64;

fn cartoon_storage_buffer_limit(limits: wgpu::Limits) -> u64 {
    limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size)
}

fn oversized_cartoon_storage_buffer(
    limit: u64,
    buffers: &[(&'static str, u64)],
) -> Option<(&'static str, u64)> {
    buffers.iter().copied().find(|(_, bytes)| *bytes > limit)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CartoonEstimateBufferBytes {
    extrude_points: u64,
    runs: u64,
    largest_geometry_buffer: u64,
    capacity: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CartoonLayout {
    backbone_corners: u32,
    corner_count: u32,
    vertex_count: u32,
    nucleic_byte_offset: u64,
}

fn cartoon_layout(
    backbone_corners: u64,
    compact_vertices: u32,
    nucleic_vertices: usize,
) -> Option<CartoonLayout> {
    let backbone_corners = u32::try_from(backbone_corners).ok()?;
    let tail = u32::try_from(nucleic_vertices).ok()?;
    Some(CartoonLayout {
        backbone_corners,
        corner_count: backbone_corners.checked_add(tail)?,
        vertex_count: compact_vertices.checked_add(tail)?,
        nucleic_byte_offset: u64::from(compact_vertices) * StdVertex::SIZE,
    })
}

#[test]
fn nucleotide_tail_follows_compact_vertices_and_adds_one_index_per_vertex() {
    let layout = cartoon_layout(600, 125, 12).unwrap();
    assert_eq!(layout.backbone_corners, 600);
    assert_eq!(layout.corner_count, 612);
    assert_eq!(layout.vertex_count, 137);
    assert_eq!(layout.nucleic_byte_offset, 125 * StdVertex::SIZE);
    assert!(cartoon_layout(u64::from(u32::MAX), 125, 12).is_none());
}

struct CartoonGeometryBytes {
    vertex_bytes: u64,
    index_bytes: u64,
}

fn cartoon_geometry_bytes(corners: u64, compact: u64) -> CartoonGeometryBytes {
    CartoonGeometryBytes {
        vertex_bytes: compact.saturating_mul(StdVertex::SIZE),
        index_bytes: corners.saturating_mul(4),
    }
}

fn cartoon_estimate_buffer_bytes(
    backbone_len: usize,
    nucleic_residue_count: usize,
    sampling_rate: u32,
    quality_factor: u32,
) -> CartoonEstimateBufferBytes {
    if backbone_len < 2 {
        return CartoonEstimateBufferBytes {
            extrude_points: 0,
            runs: 0,
            largest_geometry_buffer: 0,
            capacity: CartoonParams::SIZE,
        };
    }

    // Before tessellation each backbone interval can start its own run. Bound
    // both cross sections at an atom boundary, the caps, and an arrow shoulder.
    let intervals = (backbone_len - 1) as u64;
    let sampling = u64::from(sampling_rate.max(1));
    let samples = intervals.saturating_mul(sampling + 1);
    let quality = u64::from(quality_factor.max(4));
    let tube_vertices = (sampling + 4).saturating_mul(quality).saturating_add(2);
    let sheet_vertices = (sampling + 2) * 8 + 12;
    let tail = (nucleic_residue_count as u64).saturating_mul(MAX_VERTICES_PER_NUCLEOTIDE);
    let compact = intervals
        .saturating_mul(tube_vertices.max(sheet_vertices))
        .saturating_add(tail);
    let corners = samples.saturating_mul(quality * 6).saturating_add(tail);
    let mesh = cartoon_geometry_bytes(corners, compact);
    let geometry = mesh.vertex_bytes.saturating_add(mesh.index_bytes);
    let largest_geometry_buffer = mesh.vertex_bytes.max(mesh.index_bytes);
    let extrude_points = samples.saturating_mul(ExtrudePointGpu::SIZE);
    let runs = intervals.saturating_mul(std::mem::size_of::<RunDescriptor>() as u64);
    let capacity = CartoonParams::SIZE
        .saturating_add(ExtrudeParams::SIZE)
        .saturating_add(extrude_points)
        .saturating_add(runs)
        .saturating_add(geometry);
    CartoonEstimateBufferBytes {
        extrude_points,
        runs,
        largest_geometry_buffer,
        capacity,
    }
}

/// Runs use one profile quality per build. Their relative indices coincide
/// exactly when the sample counts and owner splits (tube_ring) coincide.
struct RibbonTopology {
    draws: Vec<IndexedDraw>,
    index_count: u32,
}

impl RibbonTopology {
    fn share(output: &mut PipelineOutput) -> Option<Self> {
        if output.runs.len() < 2 {
            return None;
        }
        // Per-chain draws save the most index bytes but raise Metal's peak
        // working set on large assemblies. Share contiguous groups instead.
        const MAX_DRAWS: usize = 6;
        let batch = output.runs.len().div_ceil(MAX_DRAWS);
        let points = &output.extrude_points;
        let same_tube = |a: &RunDescriptor, b: &RunDescriptor| {
            let rings = |r: &RunDescriptor| {
                points[r.sample_start as usize..=r.sample_end as usize]
                    .iter()
                    .map(|p| p.tube_ring)
            };
            a.vertex_count == b.vertex_count && rings(a).eq(rings(b))
        };
        let mut draws: Vec<IndexedDraw> = Vec::new();
        let mut index_count = 0;
        for (i, group) in output.runs.chunks(batch).enumerate() {
            let base = i32::try_from(group[0].compact_offset).ok()?;
            let template = output.runs.chunks(batch).take(i).position(|prev| {
                prev.len() == group.len() && prev.iter().zip(group).all(|(a, b)| same_tube(a, b))
            });
            let range = if let Some(j) = template {
                draws[j].indices()
            } else {
                let first = index_count;
                index_count += group.iter().map(|r| r.vertex_count).sum::<u32>();
                first..index_count
            };
            let first_vertex = group[0].compact_offset;
            let end = output
                .runs
                .get((i + 1) * batch)
                .map_or(output.compact_vertex_count, |run| run.compact_offset);
            draws.push(IndexedDraw {
                first_index: range.start,
                index_count: range.end - range.start,
                base_vertex: base,
                first_vertex,
                vertex_count: end - first_vertex,
            });
        }
        if u64::from(index_count) == output.total_corners {
            return None;
        }
        let mut next = 0;
        for (group, draw) in output.runs.chunks_mut(batch).zip(&draws) {
            // Uniform tubes have no arrow metadata. Only the first use writes
            // this template. Every run still writes its own compact vertices.
            let write = draw.first_index == next;
            let base = group[0].compact_offset;
            for run in group {
                run.flags = run.compact_offset - base;
                run.body_end = if write { next } else { u32::MAX };
                if write {
                    next += run.vertex_count;
                }
            }
        }
        Some(Self { draws, index_count })
    }
}

#[test]
fn ribbon_templates_preserve_cap_ranges_and_owner_splits() {
    use crate::render_input::SceneLod;
    use lin_alg::f32::Vec3;
    use patinae_mol::SecondaryStructure;
    use patinae_settings::Settings;
    use tessellation::GuidePoint;

    let settings = ResolvedSettings::resolve(&Settings::default(), None);
    let (mut pipeline, mut geom) = from_resolved_settings(&settings, SceneLod::Low);
    apply_ribbon_pipeline_settings(&mut pipeline, &settings.ribbon);
    geom.uniform_tube = true;
    let mut output = PipelineOutput::default();
    for (chain, n) in [5, 3, 5, 3, 5, 3, 5].into_iter().enumerate() {
        let mut segment = BackboneSegment {
            guide_points: (0..n)
                .map(|i| GuidePoint {
                    position: Vec3::new(i as f32, chain as f32, 0.0),
                    orientation: Vec3::new(0.0, 0.0, 1.0),
                    ss_type: SecondaryStructure::Loop,
                    atom_idx: 10 * chain as u32 + i,
                })
                .collect(),
        };
        process_segment(&mut segment, &pipeline, &geom, &mut output);
    }
    // Same length, but an extra owner boundary changes all subsequent indices.
    let last = output.runs[4];
    for point in
        &mut output.extrude_points[last.sample_start as usize + 1..=last.sample_end as usize]
    {
        point.tube_ring += 1;
    }
    let topology = RibbonTopology::share(&mut output).unwrap();
    let a = output.runs[0].vertex_count;
    let b = output.runs[1].vertex_count;
    let pair = a + b;
    assert_eq!(topology.index_count, 2 * pair + a);
    assert_eq!(topology.draws[0].indices(), 0..pair);
    assert_eq!(topology.draws[0].base_vertex, 0);
    assert_eq!(topology.draws[1].indices(), 0..pair);
    assert_eq!(
        topology.draws[1].base_vertex,
        output.runs[2].compact_offset as i32
    );
    assert_eq!(topology.draws[2].indices(), pair..2 * pair);
    assert_eq!(topology.draws[3].indices(), 2 * pair..2 * pair + a);
    assert_eq!(
        topology.draws.iter().map(|d| d.vertex_count).sum::<u32>(),
        output.compact_vertex_count
    );
}

fn cartoon_index_buffer(device: &wgpu::Device, index_bytes: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("patinae.cartoon.indices"),
        size: index_bytes,
        usage: wgpu::BufferUsages::STORAGE
            | wgpu::BufferUsages::INDEX
            | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

/// Lazy-allocated GPU resources for one rebuild. Buffers are reused
/// across rebuilds when capacity permits.
struct CartoonResources {
    clusters: Option<CartoonClusters>,
    /// Logical draw size, including repetitions of shared ribbon indices.
    corner_count: u32,
    params_buf: wgpu::Buffer,
    extrude_points_buf: wgpu::Buffer,
    runs_buf: wgpu::Buffer,
    vertex_buf: wgpu::Buffer,
    index_buf: wgpu::Buffer,
    topology: Option<RibbonTopology>,
    compact_count: u32,
}

impl CartoonResources {
    fn extrude_bind_group(
        &self,
        device: &wgpu::Device,
        compute: &CartoonExtrudeCompute,
    ) -> wgpu::BindGroup {
        compute.make_bind_group(
            device,
            &self.params_buf,
            &self.extrude_points_buf,
            &self.runs_buf,
            &self.vertex_buf,
            &self.index_buf,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct BuildSignature {
    n_atoms: u32,
    /// Hash of CPU geometry inputs. Recolour / transparency-only changes do NOT bump this.
    geom_hash: u64,
    coord_hash: u64,
    nucleic_hash: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CartoonMode {
    /// SS-aware profiles. Reads cartoon visibility in WGSL and
    /// `settings.cartoon.*`.
    Cartoon,
    /// Uniform circular tube. Reads ribbon visibility in WGSL and
    /// `settings.ribbon.*`. Forces `GeomSettings.uniform_tube = true` so every
    /// pair becomes CartoonType::Loop.
    Ribbon,
}

impl CartoonMode {
    fn rep_kind(self) -> RepKind {
        match self {
            CartoonMode::Cartoon => RepKind::Cartoon,
            CartoonMode::Ribbon => RepKind::Ribbon,
        }
    }
}

fn nucleic_geometry_enabled(mode: CartoonMode, settings: &ResolvedSettings) -> bool {
    mode == CartoonMode::Cartoon && settings.cartoon.nucleic_ladder
}

pub struct CartoonRep {
    mode: CartoonMode,
    resources: Option<CartoonResources>,
    last_build: Option<BuildSignature>,
    /// Per-rep render params (group 3 binding 0).
    render_params_buffer: wgpu::Buffer,
    render_params_bind_group: Option<wgpu::BindGroup>,
    /// `true` ⇒ next `dispatch_compute_build` will record the cs_main
    /// dispatch. Set by `build()` after geometry buffers are uploaded.
    needs_dispatch: bool,
    is_opaque_cache: bool,
}

impl CartoonRep {
    pub fn new(device: &wgpu::Device) -> Self {
        Self::with_mode(device, CartoonMode::Cartoon)
    }
    pub fn new_ribbon(device: &wgpu::Device) -> Self {
        Self::with_mode(device, CartoonMode::Ribbon)
    }
    fn with_mode(device: &wgpu::Device, mode: CartoonMode) -> Self {
        let render_params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.render_params"),
            size: CartoonParams::SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            mode,
            resources: None,
            last_build: None,
            render_params_buffer,
            render_params_bind_group: None,
            needs_dispatch: false,
            is_opaque_cache: true,
        }
    }

    pub(crate) fn clear_clusters(&mut self) {
        if let Some(resources) = self.resources.as_mut() {
            resources.clusters = None;
        }
    }

    pub(crate) fn clusters(&self) -> Option<&CartoonClusters> {
        self.resources.as_ref()?.clusters.as_ref()
    }

    pub(crate) fn prepare_clusters(
        &mut self,
        pass: &CartoonOcclusionPass,
        encoder: &mut wgpu::CommandEncoder,
        device: &wgpu::Device,
    ) -> bool {
        let Some(resources) = self.resources.as_mut() else {
            return false;
        };
        !self.needs_dispatch
            && pass.prepare_clusters(
                encoder,
                device,
                (&resources.vertex_buf, &resources.index_buf),
                resources.corner_count,
                &self.render_params_buffer,
                &mut resources.clusters,
            )
    }

    pub fn ensure_render_bind_group(
        &mut self,
        device: &wgpu::Device,
        layout: &CartoonParamsLayout,
    ) {
        if self.render_params_bind_group.is_some() {
            return;
        }
        self.render_params_bind_group =
            Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("patinae.cartoon.render_bg"),
                layout: &layout.bind_group_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.render_params_buffer.as_entire_binding(),
                }],
            }));
    }

    fn draw_geometry(&self, pass: &mut wgpu::RenderPass<'_>) {
        if let Some(part) = self.mesh_part() {
            pass.set_vertex_buffer(0, part.vertices.slice(..));
            pass.set_index_buffer(part.indices.slice(..), wgpu::IndexFormat::Uint32);
            for range in part.draw.ranges() {
                pass.draw_indexed(range.indices(), range.base_vertex, 0..1);
            }
        }
    }

    fn mesh_part(&self) -> Option<MeshPart<'_>> {
        let r = self.resources.as_ref()?;
        let draw = match &r.topology {
            Some(topology) => MeshDraw::Grouped(&topology.draws),
            None => MeshDraw::Direct(IndexedDraw {
                first_index: 0,
                index_count: r.corner_count,
                base_vertex: 0,
                first_vertex: 0,
                vertex_count: r.compact_count,
            }),
        };
        Some(MeshPart {
            topology: MeshTopology::Triangles,
            vertices: &r.vertex_buf,
            indices: &r.index_buf,
            owners: CornerOwners::PerCorner,
            draw,
        })
    }
}

fn apply_ribbon_pipeline_settings(pipeline: &mut PipelineSettings, ribbon: &RibbonSettings) {
    if ribbon.sampling > 0 {
        pipeline.sampling = (ribbon.sampling as u32).max(1);
    }
    pipeline.power_a = ribbon.power.max(0.0);
    pipeline.power_b = ribbon.power_b.max(0.0);
    pipeline.throw_factor = ribbon.throw.max(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{gib_to_bytes, mib_to_bytes};
    use crate::render_input::SceneLod;
    use crate::representations::cartoon::tessellation::GuidePoint;
    use lin_alg::f32::Vec3;
    use patinae_mol::ColorValue;
    use patinae_mol::SecondaryStructure;
    use patinae_settings::Settings;

    fn geometry_hash_for(settings: &Settings, mode: CartoonMode) -> u64 {
        let resolved = ResolvedSettings::resolve(settings, None);
        let (mut pipeline, mut geom) = from_resolved_settings(&resolved, SceneLod::High);
        if let CartoonMode::Ribbon = mode {
            apply_ribbon_pipeline_settings(&mut pipeline, &resolved.ribbon);
            geom.uniform_tube = true;
            geom.loop_radius = if resolved.ribbon.radius > 0.0 {
                resolved.ribbon.radius
            } else {
                0.3
            };
        }
        hash_cartoon_geometry(mode, &pipeline, &geom)
    }

    #[test]
    fn cartoon_mode_enables_requested_nucleotide_geometry() {
        let resolved = ResolvedSettings::resolve(&Settings::default(), None);

        assert!(nucleic_geometry_enabled(CartoonMode::Cartoon, &resolved));
    }

    #[test]
    fn cartoon_mode_honors_disabled_nucleotide_geometry() {
        let mut settings = Settings::default();
        settings.cartoon.nucleic_ladder = false;
        let resolved = ResolvedSettings::resolve(&settings, None);

        assert!(!nucleic_geometry_enabled(CartoonMode::Cartoon, &resolved));
    }

    #[test]
    fn ribbon_mode_never_enables_nucleotide_geometry() {
        let resolved = ResolvedSettings::resolve(&Settings::default(), None);

        assert!(!nucleic_geometry_enabled(CartoonMode::Ribbon, &resolved));
    }

    fn synthetic_segment(segment_id: u32, len: usize) -> BackboneSegment {
        let guide_points = (0..len)
            .map(|i| {
                let x = i as f32;
                let y = (segment_id as f32 * 0.25) + (x * 0.15).sin();
                GuidePoint {
                    position: Vec3::new(x, y, segment_id as f32),
                    orientation: Vec3::new(0.0, 1.0, 0.0),
                    ss_type: match i % 3 {
                        0 => SecondaryStructure::Helix,
                        1 => SecondaryStructure::Sheet,
                        _ => SecondaryStructure::Loop,
                    },
                    atom_idx: segment_id * 1000 + i as u32,
                }
            })
            .collect();
        BackboneSegment { guide_points }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn assert_pipeline_outputs_match(left: &PipelineOutput, right: &PipelineOutput) {
        assert_eq!(left.total_corners, right.total_corners);
        assert_eq!(left.compact_vertex_count, right.compact_vertex_count);
        assert_eq!(left.runs.len(), right.runs.len());
        assert_eq!(left.extrude_points.len(), right.extrude_points.len());

        for (a, b) in left.runs.iter().zip(&right.runs) {
            assert_eq!(a.car_type, b.car_type);
            assert_eq!(a.sample_start, b.sample_start);
            assert_eq!(a.sample_end, b.sample_end);
            assert_eq!(a.vertex_offset, b.vertex_offset);
            assert_eq!(a.compact_offset, b.compact_offset);
            assert_eq!(a.vertex_count, b.vertex_count);
            assert_eq!(a.body_end, b.body_end);
            assert_eq!(a.flags, b.flags);
        }

        for (a, b) in left.extrude_points.iter().zip(&right.extrude_points) {
            assert_eq!(a.atom_idx, b.atom_idx);
            assert_eq!(a.tube_ring, b.tube_ring);
            assert_eq!(a.position, b.position);
            assert_eq!(a.orientation, b.orientation);
        }
    }

    #[test]
    fn geometry_hash_changes_when_smooth_loops_changes() {
        let base = Settings::default();
        let mut changed = Settings::default();
        changed.cartoon.smooth_loops = true;

        assert_ne!(
            geometry_hash_for(&base, CartoonMode::Cartoon),
            geometry_hash_for(&changed, CartoonMode::Cartoon)
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn parallel_cartoon_segment_prep_matches_serial_output() {
        let resolved = ResolvedSettings::resolve(&Settings::default(), None);
        let (pipeline, geom) = from_resolved_settings(&resolved, SceneLod::High);
        let segments: Vec<_> = (0..80).map(|id| synthetic_segment(id, 8)).collect();

        assert!(should_parallelize_cartoon_prep(
            8 * segments.len(),
            segments.len()
        ));
        let serial = process_cartoon_segments_serial(segments.clone(), &pipeline, &geom);
        let parallel = process_cartoon_segments_parallel(segments, &pipeline, &geom);

        assert_pipeline_outputs_match(&serial, &parallel);
    }

    #[test]
    fn geometry_hash_changes_when_cartoon_geometry_settings_change() {
        let base_hash = geometry_hash_for(&Settings::default(), CartoonMode::Cartoon);

        let mut changed = Settings::default();
        changed.cartoon.smooth_cycles += 1;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Cartoon));

        let mut changed = Settings::default();
        changed.cartoon.sampling = 3;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Cartoon));

        let mut changed = Settings::default();
        changed.cartoon.power = 3.0;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Cartoon));
    }

    #[test]
    fn geometry_hash_ignores_cartoon_color() {
        let base = Settings::default();
        let mut changed = Settings::default();
        changed.cartoon.color = ColorValue::palette(7);

        assert_eq!(
            geometry_hash_for(&base, CartoonMode::Cartoon),
            geometry_hash_for(&changed, CartoonMode::Cartoon)
        );
    }

    #[test]
    fn ribbon_geometry_hash_changes_when_ribbon_pipeline_settings_change() {
        let base_hash = geometry_hash_for(&Settings::default(), CartoonMode::Ribbon);

        let mut changed = Settings::default();
        changed.ribbon.sampling += 1;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Ribbon));

        let mut changed = Settings::default();
        changed.ribbon.power = 3.0;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Ribbon));

        let mut changed = Settings::default();
        changed.ribbon.power_b = 0.9;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Ribbon));

        let mut changed = Settings::default();
        changed.ribbon.throw = 2.0;
        assert_ne!(base_hash, geometry_hash_for(&changed, CartoonMode::Ribbon));
    }

    #[test]
    fn ribbon_geometry_hash_ignores_ribbon_color() {
        let base = Settings::default();
        let mut changed = Settings::default();
        changed.ribbon.color = ColorValue::palette(7);

        assert_eq!(
            geometry_hash_for(&base, CartoonMode::Ribbon),
            geometry_hash_for(&changed, CartoonMode::Ribbon)
        );
    }

    #[test]
    fn cartoon_storage_buffer_limit_uses_lower_device_limit() {
        let limits = wgpu::Limits {
            max_buffer_size: gib_to_bytes(2),
            max_storage_buffer_binding_size: mib_to_bytes(512),
            ..wgpu::Limits::default()
        };

        assert_eq!(cartoon_storage_buffer_limit(limits), mib_to_bytes(512));
    }

    #[test]
    fn oversized_cartoon_storage_buffer_reports_first_excess() {
        let buffers = [("extrude_points", 64), ("runs", 129), ("vertices", 256)];

        assert_eq!(
            oversized_cartoon_storage_buffer(128, &buffers),
            Some(("runs", 129))
        );
        assert_eq!(oversized_cartoon_storage_buffer(256, &buffers), None);
    }

    #[test]
    fn cartoon_estimate_buffer_bytes_is_monotonic() {
        let base = cartoon_estimate_buffer_bytes(100, 10, 7, 32);
        assert!(cartoon_estimate_buffer_bytes(101, 10, 7, 32).capacity >= base.capacity);
        assert!(cartoon_estimate_buffer_bytes(100, 11, 7, 32).capacity >= base.capacity);
        assert!(cartoon_estimate_buffer_bytes(100, 10, 8, 32).capacity >= base.capacity);
        assert!(cartoon_estimate_buffer_bytes(100, 10, 7, 33).capacity >= base.capacity);
    }

    #[test]
    fn cartoon_estimate_buffer_bytes_bounds_pipeline_output() {
        let resolved = ResolvedSettings::resolve(&Settings::default(), None);
        let (pipeline, geom) = from_resolved_settings(&resolved, SceneLod::High);
        let segments: Vec<_> = (0..4).map(|id| synthetic_segment(id, 12)).collect();
        let backbone_len = segments.iter().map(BackboneSegment::len).sum::<usize>();
        let output = process_cartoon_segments(segments, backbone_len, &pipeline, &geom);
        let estimate =
            cartoon_estimate_buffer_bytes(backbone_len, 0, pipeline.sampling, geom.quality);

        assert!(
            estimate.extrude_points >= output.extrude_points.len() as u64 * ExtrudePointGpu::SIZE
        );
        assert!(
            estimate.runs >= output.runs.len() as u64 * std::mem::size_of::<RunDescriptor>() as u64
        );
        let mesh =
            cartoon_geometry_bytes(output.total_corners, u64::from(output.compact_vertex_count));
        assert!(estimate.largest_geometry_buffer >= mesh.vertex_bytes.max(mesh.index_bytes));
        assert!(
            estimate.capacity
                >= mesh.vertex_bytes + mesh.index_bytes + estimate.extrude_points + estimate.runs
        );
    }

    #[test]
    fn cartoon_estimate_includes_integrated_nucleotide_geometry() {
        let without_nucleotides = cartoon_estimate_buffer_bytes(100, 0, 7, 32);
        let with_nucleotides = cartoon_estimate_buffer_bytes(100, 3, 7, 32);

        assert!(
            with_nucleotides.capacity - without_nucleotides.capacity
                >= 3 * MAX_VERTICES_PER_NUCLEOTIDE * StdVertex::SIZE
        );
    }
}

fn hash_backbone(bb: &[BackboneAtom]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for b in bb {
        h.write_u32(b.position[0].to_bits());
        h.write_u32(b.position[1].to_bits());
        h.write_u32(b.position[2].to_bits());
        h.write_u32(b.atom_id);
        h.write_u32(b.flags);
    }
    h.finish()
}

fn hash_cartoon_geometry(
    mode: CartoonMode,
    pipeline: &PipelineSettings,
    geom: &GeomSettings,
) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();

    h.write_u32(mode as u32);
    h.write_u32(pipeline.sampling);
    h.write_u32(pipeline.power_a.to_bits());
    h.write_u32(pipeline.power_b.to_bits());
    h.write_u32(pipeline.throw_factor.to_bits());
    h.write_u32(pipeline.flat_cycles);
    h.write_u32(pipeline.smooth_first);
    h.write_u32(pipeline.smooth_last);
    h.write_u32(pipeline.smooth_cycles);
    h.write_u8(pipeline.smooth_loops as u8);
    h.write_u8(pipeline.refine_normals as u8);
    h.write_u8(pipeline.round_helices as u8);
    h.write_u32(pipeline.refine);

    h.write_u32(geom.helix_width.to_bits());
    h.write_u32(geom.helix_height.to_bits());
    h.write_u32(geom.sheet_width.to_bits());
    h.write_u32(geom.sheet_height.to_bits());
    h.write_u32(geom.loop_radius.to_bits());
    h.write_u32(geom.quality);
    h.write_u8(geom.fancy_sheets as u8);
    h.write_u32(geom.arrow_tip_scale.to_bits());
    h.write_u32(geom.arrow_residues);
    h.write_u8(geom.uniform_tube as u8);

    h.finish()
}

#[cfg(not(target_arch = "wasm32"))]
fn should_parallelize_cartoon_prep(backbone_len: usize, segment_count: usize) -> bool {
    backbone_len >= LARGE_CARTOON_BACKBONE_THRESHOLD
        || segment_count >= LARGE_CARTOON_SEGMENT_THRESHOLD
}

fn process_cartoon_segments_serial(
    segments: Vec<BackboneSegment>,
    pipeline_settings: &PipelineSettings,
    geom_settings: &GeomSettings,
) -> PipelineOutput {
    let mut output = PipelineOutput::default();
    for mut seg in segments {
        if seg.len() < 2 {
            continue;
        }
        process_segment(&mut seg, pipeline_settings, geom_settings, &mut output);
    }
    output
}

#[cfg(not(target_arch = "wasm32"))]
fn process_cartoon_segments_parallel(
    segments: Vec<BackboneSegment>,
    pipeline_settings: &PipelineSettings,
    geom_settings: &GeomSettings,
) -> PipelineOutput {
    let partials: Vec<_> = segments
        .into_par_iter()
        .map(|mut seg| {
            let mut output = PipelineOutput::default();
            if seg.len() >= 2 {
                process_segment(&mut seg, pipeline_settings, geom_settings, &mut output);
            }
            output
        })
        .collect();

    PipelineOutput::merge(partials)
}

#[cfg(not(target_arch = "wasm32"))]
fn process_cartoon_segments(
    segments: Vec<BackboneSegment>,
    backbone_len: usize,
    pipeline_settings: &PipelineSettings,
    geom_settings: &GeomSettings,
) -> PipelineOutput {
    if should_parallelize_cartoon_prep(backbone_len, segments.len()) {
        process_cartoon_segments_parallel(segments, pipeline_settings, geom_settings)
    } else {
        process_cartoon_segments_serial(segments, pipeline_settings, geom_settings)
    }
}

// Browser builds prepare segments on the current thread without Rayon.
#[cfg(target_arch = "wasm32")]
fn process_cartoon_segments(
    segments: Vec<BackboneSegment>,
    _backbone_len: usize,
    pipeline_settings: &PipelineSettings,
    geom_settings: &GeomSettings,
) -> PipelineOutput {
    process_cartoon_segments_serial(segments, pipeline_settings, geom_settings)
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct PosFlagsRecord {
    position: [f32; 3],
    flags_as_f32: f32,
}
const _: () = assert!(std::mem::size_of::<PosFlagsRecord>() == 16);

impl Representation for CartoonRep {
    fn mesh_parts(&self) -> MeshParts<'_> {
        Box::new(self.mesh_part().into_iter())
    }

    fn indexed_triangle_count(&self) -> u64 {
        self.resources
            .as_ref()
            .map_or(0, |r| u64::from(r.corner_count / 3))
    }

    fn kind(&self) -> RepKind {
        self.mode.rep_kind()
    }

    fn build(
        &mut self,
        input: &RenderObjectInput,
        settings: &ResolvedSettings,
        dirty: DirtyFlags,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
    ) {
        let s = input.object_settings.as_ref().unwrap_or(settings);
        let color_slot = u32::from(self.mode == CartoonMode::Ribbon);
        let transparency = super::representation_transparency(self.kind(), s);
        let alpha_mul = (1.0 - transparency).clamp(0.0, 1.0);

        // Per-rep render params upload.
        queue.write_buffer(
            &self.render_params_buffer,
            0,
            bytemuck::bytes_of(&CartoonParams {
                alpha_mul,
                color_slot,
                _pad1: 0,
                _pad2: 0,
            }),
        );

        let mesh_reuse_dirty = dirty.is_lut_only()
            || (!dirty.is_empty()
                && dirty
                    .difference(DirtyFlags::LUT_ONLY_MASK.union(DirtyFlags::DRAW_MASK))
                    .is_empty());
        let can_reuse_mesh = mesh_reuse_dirty && self.resources.is_some();
        if can_reuse_mesh && !dirty.intersects(DirtyFlags::TRANSPARENCY) {
            return;
        }

        // Opacity heuristic. Per-atom `cartoon_transparency` is now
        // resolved on the GPU via `scene_atom_cartoon_alpha`, but the
        // CPU-side decision routes the rep to opaque-fast or WBOIT path.
        // Conservatively flip to translucent if the per-rep multiplier
        // dips OR any atom carries a sub-unit override.
        let mut opaque = alpha_mul >= 0.999;
        if opaque {
            for atom in input.molecule.atoms() {
                if let Some(t) = atom.repr.cartoon_transparency {
                    if (1.0 - t.clamp(0.0, 1.0)) < 0.999 {
                        opaque = false;
                        break;
                    }
                }
            }
        }
        self.is_opaque_cache = opaque;

        // Fast path: only LUT bits dirty and we already have a built mesh.
        // Skip backbone extraction, hashing, and the entire compute pipeline.
        if can_reuse_mesh {
            return;
        }

        let gap_cutoff = s.cartoon.gap_cutoff;
        let subset_coords = subset_coordinates(input);
        let source_coords = subset_coords.as_ref().unwrap_or(input.coord_set);
        let bb = extract_filtered_backbone(input.molecule, source_coords, gap_cutoff, &|index| {
            input.includes_source_atom(index)
        });
        if bb.len() < 2 {
            self.resources = None;
            self.last_build = None;
            self.needs_dispatch = false;
            return;
        }
        let n_atoms = bb.len() as u32;

        // CPU path: orient, sample, and classify runs.
        // LOD-aware defaults plus typed cartoon settings. Recolour /
        // transparency-only settings are intentionally outside this hash.
        let (mut pipeline_settings, mut geom_settings) = from_resolved_settings(s, input.lod);
        if let CartoonMode::Ribbon = self.mode {
            apply_ribbon_pipeline_settings(&mut pipeline_settings, &s.ribbon);
            geom_settings.uniform_tube = true;
            geom_settings.loop_radius = if s.ribbon.radius > 0.0 {
                s.ribbon.radius
            } else {
                0.3
            };
        }
        let coord_hash = hash_backbone(&bb);
        let geom_hash = hash_cartoon_geometry(self.mode, &pipeline_settings, &geom_settings);
        let nucleic_geometry = prepare_nucleic_geometry(
            input.molecule,
            source_coords,
            &bb,
            nucleic_geometry_enabled(self.mode, s),
        );
        let sig = BuildSignature {
            n_atoms,
            geom_hash,
            coord_hash,
            nucleic_hash: nucleic_geometry.signature,
        };
        if self.last_build == Some(sig) {
            return;
        }
        self.last_build = Some(sig);

        let segments = segments_from_backbone_atoms(&bb);
        let mut output =
            process_cartoon_segments(segments, bb.len(), &pipeline_settings, &geom_settings);
        if output.total_corners == 0 || output.runs.is_empty() {
            self.resources = None;
            self.needs_dispatch = false;
            return;
        }
        let nucleic_vertices = nucleic_geometry.emit_vertices();
        let Some(layout) = cartoon_layout(
            output.total_corners,
            output.compact_vertex_count,
            nucleic_vertices.len(),
        ) else {
            log::warn!(
                "patinae-render: combined cartoon geometry exceeds the u32 draw limit - \
                 skipping cartoon for this object"
            );
            self.resources = None;
            self.needs_dispatch = false;
            return;
        };
        let topology = if self.mode == CartoonMode::Ribbon {
            RibbonTopology::share(&mut output)
        } else {
            None
        };
        let CartoonGeometryBytes {
            vertex_bytes,
            index_bytes,
        } = cartoon_geometry_bytes(
            u64::from(
                topology
                    .as_ref()
                    .map_or(layout.corner_count, |t| t.index_count),
            ),
            u64::from(layout.vertex_count),
        );
        let extrude_params = ExtrudeParams {
            n_runs: output.runs.len() as u32,
            corner_count: layout.corner_count,
            compact_backbone_count: output.compact_vertex_count,
            quality: geom_settings.quality,
            helix_width: geom_settings.helix_width,
            helix_height: geom_settings.helix_height,
            sheet_width: geom_settings.sheet_width,
            sheet_height: geom_settings.sheet_height,
            loop_radius: geom_settings.loop_radius,
            arrow_tip_scale: geom_settings.arrow_tip_scale,
            backbone_vertex_count: layout.backbone_corners,
            shared_indices: u32::from(topology.is_some()),
        };
        let extrude_points_bytes = (output.extrude_points.len() as u64) * ExtrudePointGpu::SIZE;
        let runs_bytes = (output.runs.len() as u64) * std::mem::size_of::<RunDescriptor>() as u64;
        let storage_buffer_limit = cartoon_storage_buffer_limit(device.limits());
        let storage_buffers = [
            ("extrude_points", extrude_points_bytes),
            ("runs", runs_bytes),
            ("vertices", vertex_bytes),
            ("indices", index_bytes),
        ];
        // Requesting adapter-aware limits can make the per-device storage
        // binding cap lower than high-end GPUs. Drop this rep gracefully
        // instead of letting buffer allocation or bind-group creation panic.
        if let Some((name, bytes)) =
            oversized_cartoon_storage_buffer(storage_buffer_limit, &storage_buffers)
        {
            log::warn!(
                "patinae-render: cartoon {name} buffer ({:.2} GiB) exceeds device \
                 storage-buffer limit ({:.2} GiB) at LOD {:?} - skipping cartoon for this object. \
                 Reduce structure size, switch to a coarser LOD, or wait for chunked emission.",
                bytes_to_gib(bytes),
                bytes_to_gib(storage_buffer_limit),
                input.lod,
            );
            self.resources = None;
            self.needs_dispatch = false;
            return;
        }

        let need_realloc = match &self.resources {
            None => true,
            Some(r) => {
                r.params_buf.size() < ExtrudeParams::SIZE
                    || r.extrude_points_buf.size() < extrude_points_bytes
                    || r.runs_buf.size() < runs_bytes
                    || r.index_buf.size() < index_bytes
                    || r.vertex_buf.size() < vertex_bytes
            }
        };

        if need_realloc {
            let params_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("patinae.cartoon.params"),
                contents: bytemuck::bytes_of(&extrude_params),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            let extrude_points_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("patinae.cartoon.extrude_points"),
                contents: bytemuck::cast_slice(&output.extrude_points),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            });
            let runs_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("patinae.cartoon.runs"),
                contents: bytemuck::cast_slice(&output.runs),
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            });
            let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("patinae.cartoon.vertices"),
                size: vertex_bytes.max(24),
                usage: wgpu::BufferUsages::STORAGE
                    | wgpu::BufferUsages::VERTEX
                    | wgpu::BufferUsages::COPY_DST
                    | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
            let index_buf = cartoon_index_buffer(device, index_bytes);
            self.resources = Some(CartoonResources {
                clusters: None,
                corner_count: layout.corner_count,
                params_buf,
                extrude_points_buf,
                runs_buf,
                vertex_buf,
                index_buf,
                topology,
                compact_count: layout.vertex_count,
            });
        } else {
            let r = self.resources.as_mut().unwrap();
            queue.write_buffer(&r.params_buf, 0, bytemuck::bytes_of(&extrude_params));
            queue.write_buffer(
                &r.extrude_points_buf,
                0,
                bytemuck::cast_slice(&output.extrude_points),
            );
            queue.write_buffer(&r.runs_buf, 0, bytemuck::cast_slice(&output.runs));

            r.compact_count = layout.vertex_count;
            r.corner_count = layout.corner_count;
            r.topology = topology;
            r.clusters = None;
        }

        if !nucleic_vertices.is_empty() {
            let r = self
                .resources
                .as_ref()
                .expect("cartoon resources allocated");
            queue.write_buffer(
                &r.vertex_buf,
                layout.nucleic_byte_offset,
                bytemuck::cast_slice(&nucleic_vertices),
            );
        }

        self.needs_dispatch = true;
    }

    fn is_opaque(&self) -> bool {
        self.is_opaque_cache
    }

    fn memory_usage(&self) -> GpuMemoryUsage {
        let mut usage = GpuMemoryUsage::default();
        usage.add(buffer_usage(&self.render_params_buffer));
        if let Some(resources) = self.resources.as_ref() {
            usage.add(buffer_usage(&resources.params_buf));
            usage.add(buffer_usage(&resources.extrude_points_buf));
            usage.add(buffer_usage(&resources.runs_buf));
            usage.add(buffer_usage(&resources.vertex_buf));
            usage.add(buffer_usage(&resources.index_buf));
        }
        if let Some(occ) = self.clusters() {
            usage.add(occ.memory_usage());
        }
        usage
    }

    fn record_translucent<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        if let Some(bg) = &self.render_params_bind_group {
            pass.set_bind_group(3, bg, &[]);
            self.draw_geometry(pass);
        }
    }

    fn record_picking<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        self.draw_geometry(pass);
    }

    /// Record the cartoon extrude compute dispatch into the shared
    /// encoder. `ctx.scene_bg` and `ctx.obj_dynamic_offset` are unused —
    /// cartoon extrude reads its own pre-computed `ExtrudePoint` buffer,
    /// not the scene-wide coords.
    fn record_compute_build(&mut self, ctx: &mut BuildCtx<'_>) -> bool {
        self.ensure_render_bind_group(ctx.device, &ctx.pipelines.cartoon_params_layout);
        if !self.needs_dispatch {
            return false;
        }
        let Some(r) = self.resources.as_mut() else {
            self.needs_dispatch = false;
            return false;
        };
        let compute_pipeline = &ctx.pipelines.cartoon_compute;
        let extrude_bg = r.extrude_bind_group(ctx.device, compute_pipeline);
        compute_pipeline.dispatch(
            ctx.encoder,
            &extrude_bg,
            r.corner_count,
            self.mode == CartoonMode::Ribbon,
        );
        self.needs_dispatch = false;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

pub(crate) fn budget_estimates(
    input: &RenderObjectInput<'_>,
    settings: &ResolvedSettings,
    mode: CartoonMode,
) -> Vec<RepMemoryEstimate> {
    let s = input.object_settings.as_ref().unwrap_or(settings);
    vec![cartoon_estimate(input, s, mode)]
}

fn cartoon_estimate(
    input: &RenderObjectInput<'_>,
    settings: &ResolvedSettings,
    mode: CartoonMode,
) -> RepMemoryEstimate {
    let bb = subset_backbone(input, settings.cartoon.gap_cutoff);
    if bb.len() < 2 {
        return RepMemoryEstimate {
            required_bytes: 0,
            scratch_bytes: 0,
            capacity_bytes: CartoonParams::SIZE,
            quality: RepQualityLevel::Full,
            can_chunk: false,
            can_skip: true,
        };
    }

    let (mut pipeline_settings, mut geom_settings) = from_resolved_settings(settings, input.lod);
    if let CartoonMode::Ribbon = mode {
        apply_ribbon_pipeline_settings(&mut pipeline_settings, &settings.ribbon);
        geom_settings.uniform_tube = true;
        geom_settings.loop_radius = if settings.ribbon.radius > 0.0 {
            settings.ribbon.radius
        } else {
            0.3
        };
    }
    let nucleic_residue_count = if nucleic_geometry_enabled(mode, settings) {
        count_nucleic_residues(&bb)
    } else {
        0
    };
    let buffers = cartoon_estimate_buffer_bytes(
        bb.len(),
        nucleic_residue_count,
        pipeline_settings.sampling,
        geom_settings.quality,
    );

    RepMemoryEstimate {
        required_bytes: buffers
            .extrude_points
            .max(buffers.runs)
            .max(buffers.largest_geometry_buffer),
        scratch_bytes: 0,
        capacity_bytes: buffers.capacity,
        quality: RepQualityLevel::Full,
        can_chunk: false,
        can_skip: true,
    }
}

/// Build temporary source-indexed coordinates once per distinct subset build.
fn subset_coordinates(input: &RenderObjectInput<'_>) -> Option<patinae_mol::CoordSet> {
    if input.object_id.0 >> 12 == 0 {
        return None;
    }
    let mut coords = patinae_mol::CoordSet::new();
    for (index, position) in input.coord_set.iter_with_atoms() {
        if input.includes_source_atom(index.as_u32()) {
            coords.add_coord(index, position);
        }
    }
    Some(coords)
}

fn subset_backbone(input: &RenderObjectInput<'_>, gap_cutoff: i32) -> Vec<BackboneAtom> {
    let subset_coords = subset_coordinates(input);
    extract_filtered_backbone(
        input.molecule,
        subset_coords.as_ref().unwrap_or(input.coord_set),
        gap_cutoff,
        &|index| input.includes_source_atom(index),
    )
}
