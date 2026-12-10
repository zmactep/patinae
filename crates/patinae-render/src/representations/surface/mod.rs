//! Surface / Mesh representation.
//!
//! Single `SurfaceRep` struct serves **two** rep kinds via a `mode` field
//! (mirroring CartoonRep's Cartoon/Ribbon pattern):
//!
//! - `SurfaceMode::Surface` → `RepKind::Surface`. Solid triangulated
//!   isosurface. Reads `settings.surface.*`. MC kernel runs with
//!   `emit_lines = 0`, output = TriangleList.
//! - `SurfaceMode::Mesh` → `RepKind::Mesh`. Wireframe of the same
//!   isosurface. Reads `settings.mesh.*` (own quality / solvent /
//!   transparency). MC kernel runs with `emit_lines = 1`, output =
//!   LineList (6 vertices per triangle, edge permutation
//!   `[0,1, 1,2, 2,0]`).
//!
//! Both modes share the entire compute machinery (density / SDF / morph
//! / MC pipelines on `RenderState`). They have **independent** voxel
//! grids — `mesh_quality` and `surface_quality` may differ, hence
//! independent textures + vertex buffers per rep instance.
//!
//! `build()` runs CPU prep (bbox, grid alloc/realloc, params upload) and
//! sets `needs_dispatch = true`. `dispatch_compute_build()` records the
//! producer chain (SAS density OR vdW SDF + SES morph) followed by the
//! marching-cubes pass into the shared encoder, then copies the atomic
//! vertex counter into byte 0 of the indirect args.
//!
//! Picking semantics: `atom_id = owner` — the atom whose
//! vdW sphere is nearest to the voxel that emitted the triangle/line.
//! `atom_id` is **object-local**; the FS prepends `obj.atom_offset` for
//! the scene-wide LUTs. `RepKind` distinguishes Surface vs Mesh clicks.

mod constants;
pub mod mc_tables;
mod tiled_build;

use bytemuck::{Pod, Zeroable};
use patinae_settings::{ResolvedSettings, SurfaceMode as SettingSurfaceMode};
use wgpu::util::DeviceExt;

use crate::compute::surface_density::{
    DensityParams, SurfaceAccelParams, SurfaceDensityCompute, SurfaceDensityInputs,
};
use crate::compute::surface_index::PackedSurface;
use crate::compute::surface_mc::{
    create_counter_buffer, create_vertex_buffer, McParams, SurfaceMcInputs,
};
use crate::compute::surface_ses_morph::{
    stencil_radius_voxels, MorphParams, SurfaceSesMorphCompute, SurfaceSesMorphInputs,
};
use crate::compute::surface_vdw_sdf::{SdfParams, SurfaceVdwSdfCompute, SurfaceVdwSdfInputs};
use crate::memory::{buffer_usage, GpuMemoryUsage};
use crate::memory::{RepBuildDecision, RepMemoryEstimate, RepQualityLevel};
use crate::picking::RepKind;
use crate::pipelines::mesh::MeshParamsLayout;
use crate::pipelines::surface::{SurfaceParams, SurfaceParamsLayout};
use crate::render_input::{RenderObjectInput, SceneLod};
use crate::representations::surface::constants::{SAS_ALPHA, SAS_ISO};
use crate::representations::{BuildCtx, DrawPhase, Representation};
use patinae_mol::{Atom, AtomIndex, DirtyFlags, RepMask};

/// Mode flag for `SurfaceRep` — selects between solid triangulated
/// surface and wireframe mesh. Mirrors `CartoonMode` (Cartoon/Ribbon).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceMode {
    /// Solid isosurface — TriangleList rendering. Reads
    /// `settings.surface.*`.
    Surface,
    /// Wireframe isomesh — LineList rendering, 6 verts per MC triangle.
    /// Reads `settings.mesh.*` (own quality / transparency / solvent).
    Mesh,
}

impl SurfaceMode {
    fn rep_kind(self) -> RepKind {
        match self {
            SurfaceMode::Surface => RepKind::Surface,
            SurfaceMode::Mesh => RepKind::Mesh,
        }
    }
    fn emit_lines(self) -> u32 {
        match self {
            SurfaceMode::Surface => 0,
            SurfaceMode::Mesh => 1,
        }
    }

    fn draw_phase(self, is_opaque: bool) -> DrawPhase {
        match (self, is_opaque) {
            (SurfaceMode::Mesh, true) => DrawPhase::FastOverlay,
            (_, true) => DrawPhase::Opaque,
            (_, false) => DrawPhase::Wboit,
        }
    }

    fn casts_shadow(self, is_opaque: bool) -> bool {
        self == SurfaceMode::Surface && is_opaque
    }
}

/// 24-byte vertex emitted by the marching-cubes pass. Mirrors
/// `representations::mesh::StdVertex`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct SurfaceVertex {
    pub position: [f32; 3],
    pub normal_oct: u32,
    pub group_id: u32,
    pub flags: u32,
}

impl SurfaceVertex {
    pub const SIZE: u64 = std::mem::size_of::<Self>() as u64;
}

const MAX_DIM: u32 = 192;
const MAX_SURFACE_VOXELS: u64 = 1_500_000;
const MAX_ACCEL_CELLS: u64 = 4_000_000;
const SURFACE_ACCEL_SUPPORT_FACTOR: f32 = 1.5;
const MAX_VERTICES: u32 = 4_000_000;
const SURFACE_TILE_TRIGGER_VOXEL_SIZE: f32 = 3.0;
const SURFACE_TILE_CORE_SPAN: f32 = 180.0;

#[derive(Debug)]
struct PendingDispatch {
    mc_params: McParams,
    bbox_min: [f32; 3],
    voxel_size: f32,
    dims: [u32; 3],
    probe_radius: f32,
    is_ses: bool,
    accel: SurfaceAccelBuild,
}

pub struct SurfaceRep {
    mode: SurfaceMode,
    parts: Vec<SurfacePart>,
    last_build: Option<BuildSignature>,

    render_params_buffer: wgpu::Buffer,
    render_params_bind_group: Option<wgpu::BindGroup>,

    /// Set by `build()` when geometry must be rebuilt; consumed by
    /// `dispatch_compute_build`.
    needs_dispatch: bool,
    is_opaque_cache: bool,
    budget_coarsened: bool,

    /// Exact-size buffers allowed by the renderer (backend and memory profile).
    exact_enabled: bool,
    /// One indexed draw over all tiles, present only for large exact builds.
    packed: Option<PackedSurface>,
}

struct SurfacePart {
    chunks: Vec<SurfaceDrawChunk>,
    /// Tiles of this part are emitted by `try_build_in_slots` into exact-size buffers.
    slot_emission: bool,
}

struct SurfaceDrawChunk {
    draw: DrawResources,
    pending: Option<PendingDispatch>,
}

struct DrawResources {
    vertex_buf: wgpu::Buffer,
    counter_buf: wgpu::Buffer,
    indirect_buf: wgpu::Buffer,
    max_vertices: u32,
}

struct SurfaceComputeScratch {
    mc_inputs: SurfaceMcInputs,
    density_inputs: Option<SurfaceDensityInputs>,
    vdw_sdf_inputs: Option<SurfaceVdwSdfInputs>,
    ses_morph_inputs: Option<SurfaceSesMorphInputs>,
}

impl SurfaceComputeScratch {
    fn record_field(&self, ctx: &mut BuildCtx<'_>, indirect: Option<&wgpu::Buffer>) {
        if let Some(inputs) = &self.density_inputs {
            ctx.pipelines.surface_density_compute.record(
                ctx.encoder,
                ctx.scene_bg,
                ctx.obj_dynamic_offset,
                inputs,
                indirect,
            );
        } else {
            ctx.pipelines.surface_vdw_sdf_compute.record(
                ctx.encoder,
                ctx.scene_bg,
                ctx.obj_dynamic_offset,
                self.vdw_sdf_inputs.as_ref().unwrap(),
                indirect,
            );
            ctx.pipelines.surface_ses_morph_compute.record(
                ctx.encoder,
                self.ses_morph_inputs.as_ref().unwrap(),
                indirect,
            );
        }
    }
}

pub(crate) struct SurfaceExportPart<'a> {
    pub(crate) vertex_buf: &'a wgpu::Buffer,
    pub(crate) indirect_buf: &'a wgpu::Buffer,
    pub(crate) max_vertices: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct BuildSignature {
    settings_hash: u64,
    parts_hash: u64,
}

impl SurfaceRep {
    fn record_geometry<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        packed: Option<&'a PackedSurface>,
    ) {
        if let Some(packed) = packed {
            pass.set_vertex_buffer(0, packed.vertices.slice(..));
            pass.set_index_buffer(packed.indices.slice(..), wgpu::IndexFormat::Uint32);
            pass.draw_indexed(0..packed.index_count, 0, 0..1);
            return;
        }
        for chunk in self.parts.iter().flat_map(|part| &part.chunks) {
            pass.set_vertex_buffer(0, chunk.draw.vertex_buf.slice(..));
            pass.draw_indirect(&chunk.draw.indirect_buf, 0);
        }
    }

    pub fn new(device: &wgpu::Device) -> Self {
        Self::with_mode(device, SurfaceMode::Surface)
    }
    pub fn new_mesh(device: &wgpu::Device) -> Self {
        Self::with_mode(device, SurfaceMode::Mesh)
    }
    fn with_mode(device: &wgpu::Device, mode: SurfaceMode) -> Self {
        // Render params struct is identical between modes (alpha_mul + pad);
        // SIZE is the same. Layout binding type differs only in label.
        let render_params_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(match mode {
                SurfaceMode::Surface => "patinae.surface.render_params",
                SurfaceMode::Mesh => "patinae.mesh.render_params",
            }),
            size: SurfaceParams::SIZE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            mode,
            parts: Vec::new(),
            last_build: None,
            render_params_buffer,
            render_params_bind_group: None,
            needs_dispatch: false,
            is_opaque_cache: true,
            budget_coarsened: false,
            exact_enabled: false,
            packed: None,
        }
    }

    /// Allows or forbids exact-size buffers and the packed index for this surface.
    ///
    /// The renderer passes its policy (backend and memory profile) before every build.
    /// Enabling takes effect at the next geometry rebuild; existing buffers stay valid.
    /// Disabling releases the packed index at once and sends parts that are still pending to
    /// the regular path; exact flat tiles of a finished build stay valid and are drawn instead.
    pub(crate) fn set_exact_build_enabled(&mut self, enabled: bool) {
        if !enabled {
            self.packed = None;
        }
        self.exact_enabled = enabled;
    }

    /// Packed opaque draw used by the color pass and by cartoon occlusion.
    pub(crate) fn packed_opaque_draw(&self) -> Option<&PackedSurface> {
        self.packed.as_ref().filter(|_| self.is_opaque_cache)
    }

    pub fn ensure_render_bind_group(
        &mut self,
        device: &wgpu::Device,
        surface_layout: &SurfaceParamsLayout,
        mesh_layout: &MeshParamsLayout,
    ) {
        if self.render_params_bind_group.is_some() {
            return;
        }
        let (label, bgl) = match self.mode {
            SurfaceMode::Surface => (
                "patinae.surface.render_bg",
                &surface_layout.bind_group_layout,
            ),
            SurfaceMode::Mesh => ("patinae.mesh.render_bg", &mesh_layout.bind_group_layout),
        };
        self.render_params_bind_group =
            Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: bgl,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.render_params_buffer.as_entire_binding(),
                }],
            }));
    }

    pub(crate) fn export_parts(&self) -> impl Iterator<Item = SurfaceExportPart<'_>> {
        self.parts.iter().flat_map(|part| {
            part.chunks.iter().map(|chunk| SurfaceExportPart {
                vertex_buf: &chunk.draw.vertex_buf,
                indirect_buf: &chunk.draw.indirect_buf,
                max_vertices: chunk.draw.max_vertices,
            })
        })
    }
}

/// Returns the requested grid spacing in ångströms before GPU limits are applied.
///
/// Columns 1–6 give the `surface_quality` or `mesh_quality` setting.
/// [`SceneLod::from_atom_count`] selects the row using the total atom count of enabled molecules.
///
/// | Scene LOD | Scene atoms     | 1 | 2    | 3   | 4     | 5   | 6    |
/// |-----------|-----------------|---|------|-----|-------|-----|------|
/// | High      | 0–9,999         | 1 | 0.5  | 1/3 | 0.25  | 0.2 | 1/6  |
/// | Medium    | 10,000–49,999   | 1 | 0.5  | 1/3 | 0.25  | 0.2 | 1/6  |
/// | Low       | 50,000–499,999  | 1 | 0.75 | 0.5 | 0.375 | 0.3 | 0.25 |
/// | Minimum   | 500,000 or more | 1 | 1    | 1   | 1     | 1   | 1    |
fn voxel_size_for_quality(quality: i32, lod: SceneLod) -> f32 {
    let q = quality.clamp(0, 6) as f32;
    let base = if q < 1.0 { 1.0 } else { 1.0 / q };
    match lod {
        SceneLod::Low => (1.5 * base).min(1.0),
        SceneLod::Minimum => 1.0,
        SceneLod::Auto | SceneLod::High | SceneLod::Medium => base,
    }
}

fn coarsened_voxel_size(requested_voxel_size: f32) -> f32 {
    (requested_voxel_size * 2.0).max(1.0)
}

fn hash_surface_atoms(atoms: &[SurfaceAccelAtom]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for atom in atoms {
        h.write_u32(atom.local_id);
        h.write_u32(atom.pos[0].to_bits());
        h.write_u32(atom.pos[1].to_bits());
        h.write_u32(atom.pos[2].to_bits());
    }
    h.finish()
}

#[derive(Debug, Clone)]
struct SurfaceBuildPrep {
    bbox_min: [f32; 3],
    dims: [u32; 3],
    voxel_size: f32,
    emit_core_min: [u32; 3],
    emit_core_max: [u32; 3],
    n_kept: usize,
    coord_hash: u64,
    max_radius: f32,
    atoms: Vec<SurfaceAccelAtom>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct SurfaceTileGeom {
    bbox_min: [f32; 3],
    dims: [u32; 3],
    voxel_size: f32,
    emit_core_min: [u32; 3],
    emit_core_max: [u32; 3],
}

#[derive(Debug, Clone, Copy)]
struct SurfaceAccelAtom {
    local_id: u32,
    pos: [f32; 3],
}

#[derive(Debug, Clone)]
struct SurfaceAtomSet {
    lo: [f32; 3],
    hi: [f32; 3],
    max_radius: f32,
    atoms: Vec<SurfaceAccelAtom>,
}

#[derive(Debug)]
struct SurfaceAccelBuild {
    params: SurfaceAccelParams,
    offsets: Vec<u32>,
    indices: Vec<u32>,
}

fn grid_layout_from_bounds(
    lo: [f32; 3],
    hi: [f32; 3],
    max_radius: f32,
    probe_radius: f32,
    requested_voxel_size: f32,
) -> ([f32; 3], [u32; 3], f32) {
    let base_span = [
        (hi[0] - lo[0]).max(0.0),
        (hi[1] - lo[1]).max(0.0),
        (hi[2] - lo[2]).max(0.0),
    ];
    let mut voxel_size = requested_voxel_size.max(1e-3);
    for _ in 0..6 {
        let margin = max_radius + probe_radius + 2.0 * voxel_size;
        let extent = [
            base_span[0] + 2.0 * margin,
            base_span[1] + 2.0 * margin,
            base_span[2] + 2.0 * margin,
        ];
        let required = required_voxel_size_for_extent(extent, requested_voxel_size);
        if required <= voxel_size * 1.001 {
            break;
        }
        voxel_size = required;
    }

    let margin = max_radius + probe_radius + 2.0 * voxel_size;
    let mut bbox_min = [0.0_f32; 3];
    let mut dims = [2_u32; 3];
    for k in 0..3 {
        bbox_min[k] = lo[k] - margin;
        let extent = base_span[k] + 2.0 * margin;
        dims[k] = ((extent / voxel_size).ceil() as u32 + 1).clamp(2, MAX_DIM);
    }
    (bbox_min, dims, voxel_size)
}

fn required_voxel_size_for_extent(extent: [f32; 3], requested_voxel_size: f32) -> f32 {
    let axis_limit = extent
        .iter()
        .map(|span| span / ((MAX_DIM - 1) as f32))
        .fold(0.0_f32, f32::max);
    // Explicitly finer sampling buys more cross-sectional detail per block.
    // The axis cap still bounds the largest texture on every device.
    let work_limit = MAX_SURFACE_VOXELS as f32 / requested_voxel_size.clamp(0.25, 1.0);
    let volume_limit = (extent[0] * extent[1] * extent[2] / work_limit).cbrt();
    axis_limit.max(volume_limit).max(requested_voxel_size)
}

fn surface_domain_from_bounds(
    lo: [f32; 3],
    hi: [f32; 3],
    max_radius: f32,
    probe_radius: f32,
    voxel_size: f32,
) -> ([f32; 3], [f32; 3]) {
    let margin = max_radius + probe_radius + 2.0 * voxel_size;
    (
        [lo[0] - margin, lo[1] - margin, lo[2] - margin],
        [hi[0] + margin, hi[1] + margin, hi[2] + margin],
    )
}

fn make_surface_build_prep(
    bbox_min: [f32; 3],
    dims: [u32; 3],
    voxel_size: f32,
    emit_core_min: [u32; 3],
    emit_core_max: [u32; 3],
    max_radius: f32,
    atoms: Vec<SurfaceAccelAtom>,
) -> SurfaceBuildPrep {
    let coord_hash = hash_surface_atoms(&atoms);
    SurfaceBuildPrep {
        bbox_min,
        dims,
        voxel_size,
        emit_core_min,
        emit_core_max,
        n_kept: atoms.len(),
        coord_hash,
        max_radius,
        atoms,
    }
}

fn make_surface_tile_geom(
    bbox_min: [f32; 3],
    dims: [u32; 3],
    voxel_size: f32,
    emit_core_min: [u32; 3],
    emit_core_max: [u32; 3],
) -> SurfaceTileGeom {
    SurfaceTileGeom {
        bbox_min,
        dims,
        voxel_size,
        emit_core_min,
        emit_core_max,
    }
}

fn atom_matches_surface_mode(atom: &Atom, mode: SettingSurfaceMode, rep_mask: RepMask) -> bool {
    match mode {
        SettingSurfaceMode::Normal => atom.state.flags.is_biomolecule(),
        SettingSurfaceMode::All => true,
        SettingSurfaceMode::Heavy => atom.is_heavy(),
        SettingSurfaceMode::Visible => atom.repr.visible_reps.is_visible(rep_mask),
        SettingSurfaceMode::VisibleHeavy => {
            atom.repr.visible_reps.is_visible(rep_mask) && atom.is_heavy()
        }
    }
}

fn solvent_setting_to_is_ses(solvent_accessible: bool) -> bool {
    // PyMOL's *_solvent settings use `on` for solvent-accessible surfaces.
    // The renderer's compute branch is named for the opposite SES path.
    !solvent_accessible
}

fn surface_atom_partitions(
    input: &RenderObjectInput,
    mode: SettingSurfaceMode,
    individual_chains: bool,
    rep_mask: RepMask,
) -> Vec<Vec<u32>> {
    if individual_chains {
        let mut parts = Vec::new();
        for subchain in input.molecule.subchains() {
            let ids: Vec<u32> = subchain
                .iter_indexed()
                .filter_map(|(atom_idx, atom)| {
                    if input.includes_source_atom(atom_idx.as_u32())
                        && atom_matches_surface_mode(atom, mode, rep_mask)
                        && input.coord_set.get_atom_coord(atom_idx).is_some()
                    {
                        Some(atom_idx.as_u32())
                    } else {
                        None
                    }
                })
                .collect();
            if !ids.is_empty() {
                parts.push(ids);
            }
        }
        parts
    } else {
        let ids: Vec<u32> = input
            .coord_set
            .iter_with_atoms()
            .filter_map(|(atom_idx, _)| {
                let atom = input.molecule.get_atom(atom_idx)?;
                (input.includes_source_atom(atom_idx.as_u32())
                    && atom_matches_surface_mode(atom, mode, rep_mask))
                .then_some(atom_idx.as_u32())
            })
            .collect();
        if ids.is_empty() {
            Vec::new()
        } else {
            vec![ids]
        }
    }
}

/// Collect object-local atoms for one semantic surface partition. Zero-radius
/// atoms are excluded from bbox/hash/accel; the compute kernels also skip
/// them, so owner ids stay object-local and aligned.
fn collect_surface_atom_set(input: &RenderObjectInput, atom_ids: &[u32]) -> Option<SurfaceAtomSet> {
    let mut lo = [f32::INFINITY; 3];
    let mut hi = [f32::NEG_INFINITY; 3];
    let mut r_max = 0.0_f32;
    let mut atoms: Vec<SurfaceAccelAtom> = Vec::with_capacity(atom_ids.len());
    for &atom_id in atom_ids {
        let atom_idx = AtomIndex(atom_id);
        let atom = match input.molecule.get_atom(atom_idx) {
            Some(a) => a,
            None => continue,
        };
        let coord = match input.coord_set.get_atom_coord(atom_idx) {
            Some(c) => c,
            None => continue,
        };
        let r = atom.effective_vdw();
        if r <= 0.0 {
            continue;
        }
        let p = [coord.x, coord.y, coord.z];
        for k in 0..3 {
            lo[k] = lo[k].min(p[k]);
            hi[k] = hi[k].max(p[k]);
        }
        r_max = r_max.max(r);
        atoms.push(SurfaceAccelAtom {
            local_id: atom_idx.as_u32(),
            pos: p,
        });
    }
    if atoms.is_empty() {
        return None;
    }
    Some(SurfaceAtomSet {
        lo,
        hi,
        max_radius: r_max,
        atoms,
    })
}

fn prepare_surface_builds_from_atom_set(
    atom_set: &SurfaceAtomSet,
    probe_radius: f32,
    requested_voxel_size: f32,
) -> Vec<SurfaceBuildPrep> {
    let mut builds = Vec::new();
    visit_surface_tiles(
        atom_set,
        probe_radius,
        requested_voxel_size,
        |tile, atoms| {
            builds.push(make_surface_build_prep(
                tile.bbox_min,
                tile.dims,
                tile.voxel_size,
                tile.emit_core_min,
                tile.emit_core_max,
                atom_set.max_radius,
                atoms.to_vec(),
            ));
        },
    );
    builds
}

/// The budget and the build must use the same occupied tiles and halo atoms.
fn visit_surface_tiles(
    atom_set: &SurfaceAtomSet,
    probe: f32,
    requested: f32,
    mut visit: impl FnMut(SurfaceTileGeom, &[SurfaceAccelAtom]),
) {
    let tiles = surface_tile_geoms(atom_set, probe, requested);
    if tiles.len() == 1 {
        visit(tiles[0], &atom_set.atoms);
        return;
    }
    let margin = 2.0 * surface_accel_cell_size(atom_set.max_radius, probe, tiles[0].voxel_size);
    // Per-axis intervals follow the x/y/z nesting in surface_tile_geoms.
    // An atom typically participates in only one tile or its direct neighbors.
    let intervals: [Vec<(f32, f32)>; 3] = std::array::from_fn(|axis| {
        let mut spans = Vec::new();
        let mut last_core = f32::NEG_INFINITY;
        for tile in &tiles {
            let lo = tile.bbox_min[axis] - margin;
            let hi = tile.bbox_min[axis] + (tile.dims[axis] - 1) as f32 * tile.voxel_size + margin;
            let core = tile.bbox_min[axis] + tile.emit_core_min[axis] as f32 * tile.voxel_size;
            if core > last_core {
                last_core = core;
                spans.push((lo, hi));
            }
        }
        spans
    });
    let mut groups = vec![Vec::new(); tiles.len()];
    for &atom in &atom_set.atoms {
        let ranges = std::array::from_fn::<_, 3, _>(|axis| {
            let spans = &intervals[axis];
            let pos = atom.pos[axis];
            spans.partition_point(|&(_, hi)| hi < pos)..spans.partition_point(|&(lo, _)| lo <= pos)
        });
        for x in ranges[0].clone() {
            for y in ranges[1].clone() {
                for z in ranges[2].clone() {
                    let i = (x * intervals[1].len() + y) * intervals[2].len() + z;
                    groups[i].push(atom);
                }
            }
        }
    }
    for (tile, atoms) in tiles.into_iter().zip(groups) {
        if !atoms.is_empty() {
            visit(tile, &atoms);
        }
    }
}

/// Plan field textures and disjoint emission cores on one integer lattice.
fn surface_tile_geoms(
    atom_set: &SurfaceAtomSet,
    probe_radius: f32,
    requested: f32,
) -> Vec<SurfaceTileGeom> {
    let (origin, dims, whole_step) = grid_layout_from_bounds(
        atom_set.lo,
        atom_set.hi,
        atom_set.max_radius,
        probe_radius,
        requested,
    );
    let whole = make_surface_tile_geom(origin, dims, whole_step, [0; 3], dims.map(|n| n - 1));
    // Refinement may spend more field samples, but must not multiply the
    // resident vertex buffers just because the user requested finer detail.
    let (_, layout_dims, layout_step) = if requested < 1.0 {
        grid_layout_from_bounds(
            atom_set.lo,
            atom_set.hi,
            atom_set.max_radius,
            probe_radius,
            1.0,
        )
    } else {
        (origin, dims, whole_step)
    };
    if layout_step <= SURFACE_TILE_TRIGGER_VOXEL_SIZE.max(requested) {
        return vec![whole];
    }
    let extent = layout_dims.map(|n| (n - 1) as f32 * layout_step);
    let counts = extent.map(|v| (v / SURFACE_TILE_CORE_SPAN).ceil().max(1.0) as u32);
    if counts == [1; 3] {
        return vec![whole];
    }

    let mut step = requested.max(1e-3);
    let (origin, cell_counts, halo) = loop {
        let (lo, hi) = surface_domain_from_bounds(
            atom_set.lo,
            atom_set.hi,
            atom_set.max_radius,
            probe_radius,
            step,
        );
        let cells = std::array::from_fn::<_, 3, _>(|i| ((hi[i] - lo[i]) / step).ceil() as u32);
        // A stride-four cube can reach two samples beyond its core.
        // Its gradients need one more sample and its SES field needs the probe halo.
        let halo = stencil_radius_voxels(probe_radius, step) + 3;
        let worst = std::array::from_fn(|i| {
            let overlap = match counts[i] {
                1 => 0,
                2 => halo,
                _ => 2 * halo,
            };
            let alignment = if counts[i] > 1 { 3 } else { 0 };
            (cells[i].div_ceil(counts[i]) + overlap + alignment) as f32 * step
        });
        // Preserve the default tile budget for thin or sparsely occupied
        // domains. Explicit detail can spend the bounded higher voxel budget.
        let full_tile_span =
            SURFACE_TILE_CORE_SPAN + 2.0 * (atom_set.max_radius + probe_radius + 3.0 * step);
        let required =
            required_voxel_size_for_extent(worst.map(|span| span.max(full_tile_span)), requested);
        if required <= step * 1.00001 {
            break (lo, cells, halo);
        }
        // Integral cell counts can change by one at a block boundary.
        step = required.max(step * 1.001);
    };
    let mut tiles = Vec::new();
    for x in 0..counts[0] {
        for y in 0..counts[1] {
            for z in 0..counts[2] {
                let index = [x, y, z];
                let boundary = |i: usize, n: u32| {
                    (u64::from(n) * u64::from(cell_counts[i]) / u64::from(counts[i])) as u32
                };
                let lo = std::array::from_fn(|i| boundary(i, index[i]));
                let hi: [u32; 3] = std::array::from_fn(|i| boundary(i, index[i] + 1));
                let field_lo = lo.map(|v| v.saturating_sub(halo) / 4 * 4);
                let dims =
                    std::array::from_fn(|i| (hi[i] + halo).min(cell_counts[i]) - field_lo[i] + 1);
                let world = |v: [u32; 3]| std::array::from_fn(|i| origin[i] + v[i] as f32 * step);
                tiles.push(make_surface_tile_geom(
                    world(field_lo),
                    dims,
                    step,
                    std::array::from_fn(|i| lo[i] - field_lo[i]),
                    std::array::from_fn(|i| hi[i] - field_lo[i]),
                ));
            }
        }
    }
    tiles
}

fn surface_accel_cell_size(max_radius: f32, probe_radius: f32, step: f32) -> f32 {
    ((max_radius + probe_radius) * SURFACE_ACCEL_SUPPORT_FACTOR)
        .max(step * 2.0)
        .max(1e-3)
}

fn prepare_surface_builds_for_atoms(
    input: &RenderObjectInput,
    atom_ids: &[u32],
    probe_radius: f32,
    requested_voxel_size: f32,
) -> Vec<SurfaceBuildPrep> {
    collect_surface_atom_set(input, atom_ids)
        .map(|atom_set| {
            prepare_surface_builds_from_atom_set(&atom_set, probe_radius, requested_voxel_size)
        })
        .unwrap_or_default()
}

fn accel_dims_for_extent(extent: [f32; 3], mut cell_size: f32) -> ([u32; 3], f32) {
    loop {
        let dims = [
            ((extent[0] / cell_size).ceil() as u32).max(1),
            ((extent[1] / cell_size).ceil() as u32).max(1),
            ((extent[2] / cell_size).ceil() as u32).max(1),
        ];
        let cells = dims[0] as u64 * dims[1] as u64 * dims[2] as u64;
        if cells <= MAX_ACCEL_CELLS {
            return (dims, cell_size);
        }
        let grow = (cells as f32 / MAX_ACCEL_CELLS as f32).cbrt().max(1.01);
        cell_size *= grow;
    }
}

fn accel_cell_id(dims: [u32; 3], c: [u32; 3]) -> usize {
    (c[0] + c[1] * dims[0] + c[2] * dims[0] * dims[1]) as usize
}

fn build_surface_accel(prep: &SurfaceBuildPrep, probe_radius: f32) -> SurfaceAccelBuild {
    let extent = [
        (prep.dims[0].saturating_sub(1) as f32) * prep.voxel_size,
        (prep.dims[1].saturating_sub(1) as f32) * prep.voxel_size,
        (prep.dims[2].saturating_sub(1) as f32) * prep.voxel_size,
    ];
    let support_radius = surface_accel_cell_size(prep.max_radius, probe_radius, prep.voxel_size);
    let (cell_dims, cell_size) = accel_dims_for_extent(extent, support_radius);
    let cell_count = (cell_dims[0] as usize) * (cell_dims[1] as usize) * (cell_dims[2] as usize);

    let mut counts = vec![0_u32; cell_count];
    for atom in &prep.atoms {
        let c = accel_cell_for_point(prep.bbox_min, cell_size, cell_dims, atom.pos);
        counts[accel_cell_id(cell_dims, c)] += 1;
    }

    let mut offsets = vec![0_u32; cell_count + 1];
    for i in 0..cell_count {
        offsets[i + 1] = offsets[i] + counts[i];
    }
    let mut heads = offsets[..cell_count].to_vec();
    let mut indices = vec![0_u32; prep.atoms.len()];
    for atom in &prep.atoms {
        let c = accel_cell_for_point(prep.bbox_min, cell_size, cell_dims, atom.pos);
        let id = accel_cell_id(cell_dims, c);
        let dst = heads[id] as usize;
        indices[dst] = atom.local_id;
        heads[id] += 1;
    }

    SurfaceAccelBuild {
        params: SurfaceAccelParams {
            origin: prep.bbox_min,
            cell_size,
            dims: cell_dims,
            max_radius: prep.max_radius,
        },
        offsets,
        indices,
    }
}

fn accel_cell_for_point(origin: [f32; 3], cell_size: f32, dims: [u32; 3], p: [f32; 3]) -> [u32; 3] {
    let mut c = [0_u32; 3];
    for k in 0..3 {
        let raw = ((p[k] - origin[k]) / cell_size).floor() as i32;
        c[k] = raw.clamp(0, dims[k] as i32 - 1) as u32;
    }
    c
}

fn make_storage_buffer<T: Pod>(device: &wgpu::Device, label: &str, data: &[T]) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::cast_slice(data),
        usage: wgpu::BufferUsages::STORAGE,
    })
}

fn make_storage_3d(
    device: &wgpu::Device,
    label: &str,
    format: wgpu::TextureFormat,
    dims: [u32; 3],
    extra_usage: wgpu::TextureUsages,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: dims[0],
            height: dims[1],
            depth_or_array_layers: dims[2],
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::COPY_SRC | extra_usage,
        view_formats: &[],
    })
}

#[allow(clippy::too_many_arguments)]
fn build_producer_inputs(
    device: &wgpu::Device,
    is_ses: bool,
    bbox_min: [f32; 3],
    voxel_size: f32,
    dims: [u32; 3],
    probe_radius: f32,
    density_view: &wgpu::TextureView,
    owner_view: &wgpu::TextureView,
    sdf_view: Option<&wgpu::TextureView>,
    cell_offsets_buf: &wgpu::Buffer,
    cell_indices_buf: &wgpu::Buffer,
    accel_params: SurfaceAccelParams,
    density_compute: &SurfaceDensityCompute,
    vdw_sdf_compute: &SurfaceVdwSdfCompute,
    ses_morph_compute: &SurfaceSesMorphCompute,
) -> (
    Option<SurfaceDensityInputs>,
    Option<SurfaceVdwSdfInputs>,
    Option<SurfaceSesMorphInputs>,
) {
    if is_ses {
        let sdf_view = sdf_view.expect("SES path needs an allocated r32float SDF view");
        let sdf_params = SdfParams {
            bbox_min,
            voxel_size,
            dims,
            _pad_a: 0,
        };
        let vdw_sdf_inputs = vdw_sdf_compute.build_inputs(
            device,
            crate::compute::surface_vdw_sdf::SurfaceVdwSdfBuildArgs {
                params: sdf_params,
                sdf_view,
                owner_view,
                cell_offsets: cell_offsets_buf,
                cell_indices: cell_indices_buf,
                accel_params,
            },
        );
        let r_vox = stencil_radius_voxels(probe_radius, voxel_size);
        let morph_params = MorphParams {
            dims,
            voxel_size,
            probe_radius,
            stencil_radius_voxels: r_vox,
            reliable_distance: accel_params.cell_size - accel_params.max_radius,
            _pad1: 0,
        };
        let ses_morph_inputs =
            ses_morph_compute.build_inputs(device, morph_params, sdf_view, density_view);
        (None, Some(vdw_sdf_inputs), Some(ses_morph_inputs))
    } else {
        let density_params = DensityParams {
            bbox_min,
            voxel_size,
            dims,
            _pad_a: 0,
            probe_radius,
            alpha: SAS_ALPHA,
            _pad0: 0.0,
            _pad1: 0.0,
        };
        let density_inputs = density_compute.build_inputs(
            device,
            crate::compute::surface_density::SurfaceDensityBuildArgs {
                params: density_params,
                density_view,
                owner_view,
                cell_offsets: cell_offsets_buf,
                cell_indices: cell_indices_buf,
                accel_params,
            },
        );
        (Some(density_inputs), None, None)
    }
}

fn make_indirect_buf(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("patinae.surface.indirect"),
        contents: bytemuck::cast_slice(&[0_u32, 1, 0, 0]),
        usage: wgpu::BufferUsages::INDIRECT
            | wgpu::BufferUsages::COPY_DST
            | wgpu::BufferUsages::COPY_SRC,
    })
}

fn surface_settings_hash(
    solvent: bool,
    probe_radius: f32,
    quality: i32,
    filter_mode: SettingSurfaceMode,
    individual_chains: bool,
    rep_mode: SurfaceMode,
    budget_coarsened: bool,
) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write_u8(solvent as u8);
    h.write_u32(probe_radius.to_bits());
    h.write_i32(quality);
    h.write_i32(filter_mode as i32);
    h.write_u8(individual_chains as u8);
    h.write_u32(rep_mode as u32);
    h.write_u8(budget_coarsened as u8);
    h.finish()
}

fn has_surface_draw_chunks(parts: &[SurfacePart]) -> bool {
    parts.iter().any(|part| !part.chunks.is_empty())
}

fn surface_geometry_invalidating_dirty() -> DirtyFlags {
    DirtyFlags::COORDS | DirtyFlags::TOPOLOGY | DirtyFlags::LOD
}

fn can_reuse_surface_geometry(
    dirty: DirtyFlags,
    has_geometry: bool,
    last_build: Option<BuildSignature>,
    settings_hash: u64,
) -> bool {
    has_geometry
        && last_build.is_some_and(|sig| sig.settings_hash == settings_hash)
        && !dirty.intersects(surface_geometry_invalidating_dirty())
}

fn surface_parts_hash(parts: &[Vec<SurfaceBuildPrep>]) -> u64 {
    use std::hash::Hasher;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write_usize(parts.len());
    for tiles in parts {
        h.write_usize(tiles.len());
        for prep in tiles {
            h.write_usize(prep.n_kept);
            h.write_u64(prep.coord_hash);
            h.write_u32(prep.voxel_size.to_bits());
            h.write_u32(prep.dims[0]);
            h.write_u32(prep.dims[1]);
            h.write_u32(prep.dims[2]);
            for value in prep.emit_core_min {
                h.write_u32(value);
            }
            for value in prep.emit_core_max {
                h.write_u32(value);
            }
        }
    }
    h.finish()
}

struct DrawAllocArgs {
    max_vertices: u32,
}

fn create_retry_dispatch_args(device: &wgpu::Device) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("patinae.surface.retry_args"),
        size: 12,
        usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn allocate_draw_resources(device: &wgpu::Device, args: DrawAllocArgs) -> DrawResources {
    let max_vertices = args.max_vertices;
    // A zero logical size is the placeholder of exact slot emission; keep a valid 1-vertex buffer.
    let vertex_buf = create_vertex_buffer(device, max_vertices.max(1));
    let counter_buf = create_counter_buffer(device);
    let indirect_buf = make_indirect_buf(device);

    DrawResources {
        vertex_buf,
        counter_buf,
        indirect_buf,
        max_vertices,
    }
}

fn max_vertices_for_tile(mode: SurfaceMode, prep: &SurfaceBuildPrep) -> u32 {
    max_vertices_for_tile_geom(mode, prep.dims, prep.emit_core_min, prep.emit_core_max)
}

fn max_vertices_for_tile_geom(
    mode: SurfaceMode,
    dims: [u32; 3],
    emit_core_min: [u32; 3],
    emit_core_max: [u32; 3],
) -> u32 {
    let per_cube = match mode {
        SurfaceMode::Surface => 6u64,
        SurfaceMode::Mesh => 12u64,
    };
    let cubes: u64 = (0..3)
        .map(|i| u64::from(emit_core_max[i] - emit_core_min[i]))
        .product();
    // A stride-four fallback must fit even if every cube emits five
    // triangles. MAX_DIM gives at most 48^3 such cubes per tile.
    let coarse_cubes: u64 = dims
        .into_iter()
        .map(|n| u64::from((n - 1).div_ceil(4)))
        .product();
    let worst_coarse_vertices = coarse_cubes * (if mode == SurfaceMode::Mesh { 30 } else { 15 });
    (cubes * per_cube)
        .max(worst_coarse_vertices)
        .clamp(64, u64::from(MAX_VERTICES)) as u32
}

/// Consecutive producer/MC passes in the same encoder reuse these textures.
struct SurfaceFields {
    field: wgpu::TextureView,
    owner: wgpu::TextureView,
    sdf: Option<wgpu::TextureView>,
}

impl SurfaceFields {
    fn new(device: &wgpu::Device, dims: [u32; 3], ses: bool) -> Self {
        let view = |label, format, extra| {
            make_storage_3d(device, label, format, dims, extra).create_view(&Default::default())
        };
        let field = view(
            "patinae.surface.density",
            wgpu::TextureFormat::Rgba16Float,
            wgpu::TextureUsages::empty(),
        );
        let owner = view(
            "patinae.surface.owner",
            wgpu::TextureFormat::R32Uint,
            wgpu::TextureUsages::empty(),
        );
        let sdf = ses.then(|| {
            view(
                "patinae.surface.vdw_sdf",
                wgpu::TextureFormat::R32Float,
                wgpu::TextureUsages::TEXTURE_BINDING,
            )
        });
        Self { field, owner, sdf }
    }

    fn extend_dims(current: [u32; 3], tile: [u32; 3]) -> [u32; 3] {
        std::array::from_fn(|i| current[i].max(tile[i]))
    }
}

#[allow(clippy::too_many_arguments)]
fn build_compute_scratch(
    device: &wgpu::Device,
    pending: &PendingDispatch,
    draw: &DrawResources,
    fields: &SurfaceFields,
    overflow: &wgpu::Buffer,
    density_compute: &SurfaceDensityCompute,
    vdw_sdf_compute: &SurfaceVdwSdfCompute,
    ses_morph_compute: &SurfaceSesMorphCompute,
    mc_compute: &crate::compute::surface_mc::SurfaceMcCompute,
) -> SurfaceComputeScratch {
    let cell_offsets_buf = make_storage_buffer(
        device,
        "patinae.surface.cell_offsets",
        &pending.accel.offsets,
    );
    let cell_indices_buf = make_storage_buffer(
        device,
        "patinae.surface.cell_indices",
        &pending.accel.indices,
    );

    let mc_inputs = mc_compute.build_inputs(
        device,
        pending.mc_params,
        &fields.field,
        &fields.owner,
        &draw.vertex_buf,
        &draw.counter_buf,
        overflow,
    );
    let (density_inputs, vdw_sdf_inputs, ses_morph_inputs) = build_producer_inputs(
        device,
        pending.is_ses,
        pending.bbox_min,
        pending.voxel_size,
        pending.dims,
        pending.probe_radius,
        &fields.field,
        &fields.owner,
        fields.sdf.as_ref(),
        &cell_offsets_buf,
        &cell_indices_buf,
        pending.accel.params,
        density_compute,
        vdw_sdf_compute,
        ses_morph_compute,
    );

    SurfaceComputeScratch {
        mc_inputs,
        density_inputs,
        vdw_sdf_inputs,
        ses_morph_inputs,
    }
}

impl Representation for SurfaceRep {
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
        // Mode dispatch — Surface reads s.surface.*, Mesh reads s.mesh.*.
        let (transparency, quality, solvent_accessible, solvent_radius) = match self.mode {
            SurfaceMode::Surface => (
                s.surface.transparency,
                s.surface.quality,
                s.surface.solvent,
                s.surface.solvent_radius,
            ),
            SurfaceMode::Mesh => (
                s.mesh.transparency,
                s.mesh.quality,
                s.mesh.solvent,
                s.mesh.solvent_radius,
            ),
        };
        let transparency = transparency.clamp(0.0, 1.0);
        let alpha_mul = 1.0 - transparency;
        let (color_smoothing, color_smoothing_threshold) = match self.mode {
            SurfaceMode::Surface => (
                s.surface.color_smoothing.max(0) as f32,
                s.surface.color_smoothing_threshold.max(0.0),
            ),
            SurfaceMode::Mesh => (0.0, 0.0),
        };

        // Render params struct is identical for Surface (SurfaceParams) and
        // Mesh (MeshParams) in size and alpha offset. Mesh ignores the
        // smoothing slots.
        queue.write_buffer(
            &self.render_params_buffer,
            0,
            bytemuck::bytes_of(&SurfaceParams {
                alpha_mul,
                color_smoothing,
                color_smoothing_threshold,
                _pad2: 0.0,
            }),
        );

        let probe_radius = solvent_radius.max(0.0);
        let requested_voxel_size = voxel_size_for_quality(quality, input.lod);
        let requested_voxel_size = if self.budget_coarsened {
            coarsened_voxel_size(requested_voxel_size)
        } else {
            requested_voxel_size
        };
        let is_ses = solvent_setting_to_is_ses(solvent_accessible);
        let filter_mode = s.surface.mode;
        let individual_chains = s.surface.individual_chains;
        let settings_hash = surface_settings_hash(
            is_ses,
            probe_radius,
            quality,
            filter_mode,
            individual_chains,
            self.mode,
            self.budget_coarsened,
        );
        let reuse_geometry = can_reuse_surface_geometry(
            dirty,
            has_surface_draw_chunks(&self.parts),
            self.last_build,
            settings_hash,
        );
        if reuse_geometry && !dirty.intersects(DirtyFlags::TRANSPARENCY) {
            return;
        }

        // Opacity heuristic. Per-rep transparency override scan only
        // applies in Surface mode (per-atom surface_transparency).
        // Mesh has no per-atom alpha override field (yet).
        let mut opaque = match self.mode {
            SurfaceMode::Surface => alpha_mul >= 0.999,
            SurfaceMode::Mesh => transparency <= 0.0,
        };
        if opaque && self.mode == SurfaceMode::Surface {
            for atom in input.molecule.atoms() {
                if let Some(t) = atom.repr.surface_transparency {
                    if (1.0 - t.clamp(0.0, 1.0)) < 0.999 {
                        opaque = false;
                        break;
                    }
                }
            }
        }
        self.is_opaque_cache = opaque;

        if reuse_geometry {
            return;
        }

        let rep_mask = match self.mode {
            SurfaceMode::Surface => RepMask::SURFACE,
            SurfaceMode::Mesh => RepMask::MESH,
        };
        let partitions = surface_atom_partitions(input, filter_mode, individual_chains, rep_mask);
        let part_preps: Vec<Vec<SurfaceBuildPrep>> = partitions
            .iter()
            .filter_map(|ids| {
                let tiles = prepare_surface_builds_for_atoms(
                    input,
                    ids,
                    probe_radius,
                    requested_voxel_size,
                );
                (!tiles.is_empty()).then_some(tiles)
            })
            .collect();
        let sig = BuildSignature {
            settings_hash,
            parts_hash: surface_parts_hash(&part_preps),
        };
        if self.last_build == Some(sig) {
            return;
        }
        // The geometry changes from here on (rebuilt or cleared): the packed index is stale.
        self.packed = None;
        if part_preps.is_empty() {
            self.parts.clear();
            self.last_build = None;
            self.needs_dispatch = false;
            return;
        }
        self.last_build = Some(sig);

        for (part_index, tiles) in part_preps.iter().enumerate() {
            if part_index >= self.parts.len() {
                self.parts.push(SurfacePart {
                    chunks: Vec::new(),
                    slot_emission: false,
                });
            }

            let part = &mut self.parts[part_index];
            // Decided once per build; allocation here and emission later read the same flag.
            let slot_emission = tiled_build::uses_slot_emission(
                self.exact_enabled,
                self.mode == SurfaceMode::Surface,
                input.molecule.atom_count(),
                tiles.len(),
            );
            part.slot_emission = slot_emission;
            for (tile_index, prep) in tiles.iter().enumerate() {
                let max_vertices = max_vertices_for_tile(self.mode, prep);
                // Physical size decides: exact buffers are smaller than the logical limit.
                let need_realloc = slot_emission
                    || part
                        .chunks
                        .get(tile_index)
                        .map(|chunk| chunk.draw.vertex_buf.size() < u64::from(max_vertices) * 24)
                        .unwrap_or(true);
                let alloc = DrawAllocArgs {
                    max_vertices: if slot_emission { 0 } else { max_vertices },
                };

                let dims = prep.dims;
                let bbox_min = prep.bbox_min;
                let voxel_size = prep.voxel_size;
                let accel = build_surface_accel(prep, probe_radius);

                let (iso, invert_inside) = if is_ses {
                    (0.0_f32, 1_u32)
                } else {
                    (SAS_ISO, 0_u32)
                };
                let mc_params = McParams {
                    bbox_min,
                    voxel_size,
                    dims,
                    iso,
                    max_vertices,
                    invert_inside,
                    emit_lines: self.mode.emit_lines(),
                    _pad1: 0,
                    emit_core_min: prep.emit_core_min,
                    _pad2: 0.0,
                    emit_core_max: prep.emit_core_max,
                    _pad3: 0.0,
                };

                let pending = PendingDispatch {
                    mc_params,
                    bbox_min,
                    voxel_size,
                    dims,
                    probe_radius,
                    is_ses,
                    accel,
                };

                if tile_index >= part.chunks.len() {
                    let draw = allocate_draw_resources(device, alloc);
                    part.chunks.push(SurfaceDrawChunk {
                        draw,
                        pending: Some(pending),
                    });
                } else if need_realloc {
                    let draw = allocate_draw_resources(device, alloc);
                    part.chunks[tile_index] = SurfaceDrawChunk {
                        draw,
                        pending: Some(pending),
                    };
                } else {
                    part.chunks[tile_index].pending = Some(pending);
                }
            }
            part.chunks.truncate(tiles.len());
        }
        self.parts.truncate(part_preps.len());
        self.needs_dispatch = true;
    }

    fn is_opaque(&self) -> bool {
        self.is_opaque_cache
    }

    fn draw_phase(&self) -> DrawPhase {
        self.mode.draw_phase(self.is_opaque_cache)
    }

    fn casts_shadow(&self) -> bool {
        self.mode.casts_shadow(self.is_opaque_cache)
    }

    fn memory_usage(&self) -> GpuMemoryUsage {
        let mut usage = GpuMemoryUsage::default();
        usage.add(buffer_usage(&self.render_params_buffer));
        for part in &self.parts {
            for chunk in &part.chunks {
                usage.add(buffer_usage(&chunk.draw.vertex_buf));
                usage.add(buffer_usage(&chunk.draw.counter_buf));
                usage.add(buffer_usage(&chunk.draw.indirect_buf));
            }
        }
        if let Some(packed) = &self.packed {
            usage.add(buffer_usage(&packed.vertices));
            usage.add(buffer_usage(&packed.indices));
        }
        usage
    }

    fn record_translucent<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let bg = match self.render_params_bind_group.as_ref() {
            Some(b) => b,
            None => return,
        };
        pass.set_bind_group(3, bg, &[]);
        // Weighted blended transparency accumulates in the original per-tile draw order.
        self.record_geometry(pass, self.packed_opaque_draw());
    }

    fn record_picking<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        self.record_geometry(pass, self.packed.as_ref());
    }

    /// Record the producer + MC dispatch chain into the shared encoder.
    /// Pipelines are sourced from `ctx.pipelines`.
    fn record_compute_build(&mut self, ctx: &mut BuildCtx<'_>) -> bool {
        self.ensure_render_bind_group(
            ctx.device,
            &ctx.pipelines.surface_params_layout,
            &ctx.pipelines.mesh_params_layout,
        );
        if !self.needs_dispatch {
            return false;
        }
        if ctx.stage == crate::representations::BuildStage::SceneSync
            && self.try_build_in_slots(ctx)
        {
            return true;
        }
        let density_compute = &ctx.pipelines.surface_density_compute;
        let vdw_sdf_compute = &ctx.pipelines.surface_vdw_sdf_compute;
        let ses_morph_compute = &ctx.pipelines.surface_ses_morph_compute;
        let mc_compute = &ctx.pipelines.surface_mc_compute;

        let mut pending = self
            .parts
            .iter()
            .flat_map(|p| &p.chunks)
            .filter_map(|c| c.pending.as_ref());
        let Some(first) = pending.next() else {
            self.needs_dispatch = false;
            return false;
        };
        let (dims, ses) = pending.fold((first.dims, first.is_ses), |(dims, ses), tile| {
            (
                SurfaceFields::extend_dims(dims, tile.dims),
                ses || tile.is_ses,
            )
        });
        let fields = SurfaceFields::new(ctx.device, dims, ses);
        // New regular emission replaces geometry, so a packed index of the previous build is stale.
        self.packed = None;
        for part in &mut self.parts {
            if part.slot_emission && part.chunks.iter().any(|chunk| chunk.pending.is_some()) {
                // The exact step did not run for this build: regular path at the logical reserve.
                for chunk in &mut part.chunks {
                    if let Some(pending) = &chunk.pending {
                        chunk.draw.vertex_buf =
                            create_vertex_buffer(ctx.device, pending.mc_params.max_vertices);
                        chunk.draw.max_vertices = pending.mc_params.max_vertices;
                    }
                }
                part.slot_emission = false;
            }
            let overflow = make_storage_buffer(ctx.device, "patinae.surface.overflow", &[0u32]);
            let mut deferred = Vec::new();
            for chunk in &mut part.chunks {
                let Some(pending) = chunk.pending.take() else {
                    continue;
                };
                let draw = &chunk.draw;
                mc_compute.reset_counter(ctx.queue, &draw.counter_buf);
                let scratch = build_compute_scratch(
                    ctx.device,
                    &pending,
                    draw,
                    &fields,
                    &overflow,
                    density_compute,
                    vdw_sdf_compute,
                    ses_morph_compute,
                    mc_compute,
                );
                scratch.record_field(ctx, None);
                mc_compute.dispatch(ctx.encoder, &scratch.mc_inputs);
                deferred.push((scratch, draw));
            }
            // One argument buffer is sufficient: the copies and indirect
            // dispatches are ordered in the same command encoder.
            let args = create_retry_dispatch_args(ctx.device);
            for (index, (scratch, draw)) in deferred.into_iter().rev().enumerate() {
                mc_compute.prepare_retry(ctx.encoder, &scratch.mc_inputs, &draw.counter_buf, &args);
                if index > 0 {
                    scratch.record_field(ctx, Some(&args));
                }
                mc_compute.retry(ctx.encoder, &scratch.mc_inputs, &args);
                ctx.encoder
                    .copy_buffer_to_buffer(&draw.counter_buf, 0, &draw.indirect_buf, 0, 4);
            }
        }
        self.needs_dispatch = false;
        true
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn apply_budget_decision(
        &mut self,
        decision: RepBuildDecision,
        quality: RepQualityLevel,
    ) -> bool {
        let budget_coarsened = matches!(
            (decision, quality),
            (RepBuildDecision::Downgrade, RepQualityLevel::Coarsened)
        );
        let changed = self.budget_coarsened != budget_coarsened;
        self.budget_coarsened = budget_coarsened;
        changed
    }
}

pub(crate) fn budget_estimates(
    input: &RenderObjectInput<'_>,
    settings: &ResolvedSettings,
    mode: SurfaceMode,
) -> Vec<RepMemoryEstimate> {
    let s = input.object_settings.as_ref().unwrap_or(settings);
    let quality = match mode {
        SurfaceMode::Surface => s.surface.quality,
        SurfaceMode::Mesh => s.mesh.quality,
    };
    let requested = voxel_size_for_quality(quality, input.lod);
    let filter_mode = s.surface.mode;
    let individual_chains = s.surface.individual_chains;
    let rep_mask = match mode {
        SurfaceMode::Surface => RepMask::SURFACE,
        SurfaceMode::Mesh => RepMask::MESH,
    };
    let partitions = surface_atom_partitions(input, filter_mode, individual_chains, rep_mask);
    let atom_sets: Vec<_> = partitions
        .iter()
        .filter_map(|ids| collect_surface_atom_set(input, ids))
        .collect();
    let mut estimates = Vec::with_capacity(2);
    estimates.push(surface_estimate(
        &atom_sets,
        s,
        mode,
        requested,
        RepQualityLevel::Full,
    ));
    let coarsened = coarsened_voxel_size(requested);
    if coarsened > requested * 1.001 {
        estimates.push(surface_estimate(
            &atom_sets,
            s,
            mode,
            coarsened,
            RepQualityLevel::Coarsened,
        ));
    }
    estimates
}

fn surface_estimate(
    atom_sets: &[SurfaceAtomSet],
    settings: &ResolvedSettings,
    mode: SurfaceMode,
    requested_voxel_size: f32,
    quality: RepQualityLevel,
) -> RepMemoryEstimate {
    let probe_radius = match mode {
        SurfaceMode::Surface => settings.surface.solvent_radius,
        SurfaceMode::Mesh => settings.mesh.solvent_radius,
    }
    .max(0.0);
    let mut capacity_bytes = SurfaceParams::SIZE;
    let mut field_dims = [0; 3];
    let mut accel_bytes = 16 * atom_sets.len() as u64;
    let mut required_bytes = SurfaceParams::SIZE;

    for atom_set in atom_sets {
        visit_surface_tiles(
            atom_set,
            probe_radius,
            requested_voxel_size,
            |tile, atoms| {
                let vertex_bytes = u64::from(max_vertices_for_tile_geom(
                    mode,
                    tile.dims,
                    tile.emit_core_min,
                    tile.emit_core_max,
                ))
                .saturating_mul(SurfaceVertex::SIZE);
                let chunk_bytes = vertex_bytes.saturating_add(20).saturating_add(16);
                capacity_bytes = capacity_bytes.saturating_add(chunk_bytes);
                field_dims = SurfaceFields::extend_dims(field_dims, tile.dims);
                let extent = tile.dims.map(|n| (n - 1) as f32 * tile.voxel_size);
                let size =
                    surface_accel_cell_size(atom_set.max_radius, probe_radius, tile.voxel_size);
                let (bins, _) = accel_dims_for_extent(extent, size);
                let offsets = bins.into_iter().map(u64::from).product::<u64>() + 1;
                // Each tile owns its bin buffers until the encoder completes.
                accel_bytes += 4 * (offsets + atoms.len() as u64);

                required_bytes = required_bytes.max(vertex_bytes);
            },
        );
    }

    let ses = match mode {
        SurfaceMode::Surface => !settings.surface.solvent,
        SurfaceMode::Mesh => !settings.mesh.solvent,
    };
    let bytes_per_voxel = if ses { 16 } else { 12 };
    let scratch_bytes =
        field_dims.into_iter().map(u64::from).product::<u64>() * bytes_per_voxel + accel_bytes;
    RepMemoryEstimate {
        required_bytes,
        scratch_bytes,
        capacity_bytes,
        quality,
        can_chunk: false,
        can_skip: true,
    }
}

#[test]
fn explicit_surface_quality_refines_large_domains_on_a_shared_lattice() {
    for (half_span, expected_tiles) in [(137.129, 1), (200.0, 27)] {
        let atoms = SurfaceAtomSet {
            lo: [-half_span; 3],
            hi: [half_span; 3],
            max_radius: 1.8,
            atoms: vec![],
        };
        let mut previous = f32::INFINITY;
        for quality in [1, 2, 4] {
            let tiles =
                surface_tile_geoms(&atoms, 1.4, voxel_size_for_quality(quality, SceneLod::Low));
            let step = tiles[0].voxel_size;
            assert_eq!(
                tiles.len(),
                expected_tiles,
                "quality must not multiply resident draw buffers"
            );
            assert!(
                step < previous * 0.95,
                "quality={quality}, step={step}, previous={previous}"
            );
            previous = step;
            let origin = tiles[0].bbox_min;
            let mut core_cells = 0u64;
            let mut extent = [0u32; 3];
            for t in tiles {
                assert!(t.dims.iter().all(|d| *d <= MAX_DIM));
                let cell = |v: f32, i: usize| {
                    let n = (v - origin[i]) / step;
                    assert!((n - n.round()).abs() < 1e-3);
                    n.round() as u32
                };
                let mut cells = 1u64;
                for (i, end) in extent.iter_mut().enumerate() {
                    let start = cell(t.bbox_min[i], i);
                    let lo = start + t.emit_core_min[i];
                    let hi = start + t.emit_core_max[i];
                    assert!(cell(t.bbox_min[i], i) <= lo);
                    assert!(cell(t.bbox_min[i], i) + t.dims[i] > hi);
                    *end = (*end).max(hi);
                    cells *= u64::from(hi - lo);
                }
                core_cells += cells;
            }
            assert_eq!(
                core_cells,
                extent.into_iter().map(u64::from).product::<u64>()
            );
        }
    }
}

#[cfg(test)]
fn weld_vertices(vertices: &[[f32; 3]], tolerance: f32) -> Vec<usize> {
    use std::collections::BTreeMap;
    let mut buckets: BTreeMap<[i64; 3], Vec<usize>> = BTreeMap::new();
    let mut unique: Vec<[f32; 3]> = Vec::new();
    vertices
        .iter()
        .map(|&p| {
            let key = p.map(|v| (v / tolerance).floor() as i64);
            for dz in -1..=1 {
                for dy in -1..=1 {
                    for dx in -1..=1 {
                        if let Some(indices) = buckets.get(&[key[0] + dx, key[1] + dy, key[2] + dz])
                        {
                            for &index in indices {
                                if (0..3)
                                    .all(|axis| (p[axis] - unique[index][axis]).abs() <= tolerance)
                                {
                                    return index;
                                }
                            }
                        }
                    }
                }
            }
            let index = unique.len();
            unique.push(p);
            buckets.entry(key).or_default().push(index);
            index
        })
        .collect()
}

#[cfg(test)]
/// Weld flat MC output and require two incident faces for every edge.
fn assert_closed_mesh(vertices: &[[f32; 3]], tolerance: f32) {
    use std::collections::BTreeMap;
    assert!(!vertices.is_empty());
    assert_eq!(vertices.len() % 3, 0);
    let ids = weld_vertices(vertices, tolerance);
    let mut edges = BTreeMap::new();
    for points in ids.as_chunks::<3>().0 {
        for (a, b) in [(0, 1), (1, 2), (2, 0)] {
            assert_ne!(points[a], points[b], "degenerate triangle");
            let edge = if points[a] < points[b] {
                (points[a], points[b])
            } else {
                (points[b], points[a])
            };
            *edges.entry(edge).or_insert(0) += 1;
        }
    }
    assert!(
        edges.values().all(|&count| count == 2),
        "open or non-manifold mesh"
    );
}

#[cfg(test)]
fn test_packed_triangle(device: &wgpu::Device) -> PackedSurface {
    let buffer = |usage| {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: 24,
            usage,
            mapped_at_creation: false,
        })
    };
    PackedSurface {
        vertices: buffer(wgpu::BufferUsages::VERTEX),
        indices: buffer(wgpu::BufferUsages::INDEX),
        index_count: 3,
    }
}

#[test]
#[ignore = "requires real GPU"]
fn gpu_withdrawn_exact_policy_stops_the_packed_draw_until_a_rebuild() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("GPU adapter required; do not silently skip");
    let (device, _queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut rep = SurfaceRep::new(&device);
    rep.set_exact_build_enabled(true);
    rep.packed = Some(test_packed_triangle(&device));
    rep.set_exact_build_enabled(true);
    assert!(
        rep.packed_opaque_draw().is_some(),
        "an unchanged policy keeps the packed index"
    );
    rep.set_exact_build_enabled(false);
    assert!(
        rep.packed_opaque_draw().is_none(),
        "a budgeted or non-Metal policy must not keep the packed index"
    );
    rep.set_exact_build_enabled(true);
    assert!(
        rep.packed_opaque_draw().is_none(),
        "re-enabling waits for the next exact build instead of reviving a dropped index"
    );
}

#[test]
#[ignore = "requires real GPU"]
fn gpu_rebuild_without_surface_atoms_drops_the_packed_index() {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("GPU adapter required; do not silently skip");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut rep = SurfaceRep::new(&device);
    rep.packed = Some(test_packed_triangle(&device));
    assert!(rep.packed_opaque_draw().is_some());

    let mut hidden = patinae_mol::AtomBuilder::new()
        .name("C")
        .element_symbol("C")
        .build();
    hidden.repr.visible_reps = RepMask::NONE;
    let molecule = patinae_mol::MoleculeBuilder::new("hidden")
        .add_atom(hidden, lin_alg::f32::Vec3::new(0.0, 0.0, 0.0))
        .build();
    let coord_set = molecule.current_coord_set().expect("coord set");
    let input = RenderObjectInput {
        instances: None,
        object_id: crate::ObjectId(1),
        molecule: &molecule,
        coord_set,
        transform: crate::render_input::IDENTITY_TRANSFORM,
        visible_reps: RepMask::SURFACE,
        draw_reps: RepMask::SURFACE,
        object_settings: None,
        colors: crate::RenderAtomColors::Separate {
            base: &[],
            reps: &[],
        },
        atom_markers: &[],
        recent_atom_markers: None,
        marker_updates: &[],
        has_markers: false,
        lod: SceneLod::Auto,
        dirty: DirtyFlags::ALL,
    };
    let settings = ResolvedSettings::resolve(&patinae_settings::Settings::default(), None);
    rep.build(&input, &settings, DirtyFlags::ALL, &device, &queue);
    assert!(
        rep.packed_opaque_draw().is_none(),
        "a surface without atoms must not keep drawing or picking the previous packed index"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_gpu_buffer(device: &wgpu::Device, buffer: &wgpu::Buffer) -> Vec<u8> {
        let (tx, rx) = std::sync::mpsc::channel();
        buffer
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |r| tx.send(r).unwrap());
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(std::time::Duration::from_secs(30)),
            })
            .unwrap();
        rx.recv().unwrap().unwrap();
        let data = buffer
            .slice(..)
            .get_mapped_range()
            .expect("readback range is mapped and has no overlapping views")
            .to_vec();
        buffer.unmap();
        data
    }

    fn read_gpu_buffer(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &wgpu::Buffer,
        size: u64,
    ) -> Vec<u8> {
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_buffer_to_buffer(source, 0, &staging, 0, size);
        queue.submit([encoder.finish()]);
        map_gpu_buffer(device, &staging)
    }

    fn read_gpu_texture(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        source: &wgpu::Texture,
        bytes_per_pixel: u32,
        dims: [u32; 3],
    ) -> Vec<u8> {
        let dims = wgpu::Extent3d {
            width: dims[0],
            height: dims[1],
            depth_or_array_layers: dims[2],
        };
        let row_bytes = dims.width * bytes_per_pixel;
        let padded = row_bytes.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let staging = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(padded)
                * u64::from(dims.height)
                * u64::from(dims.depth_or_array_layers),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            source.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(dims.height),
                },
            },
            dims,
        );
        queue.submit([encoder.finish()]);
        map_gpu_buffer(device, &staging)
            .chunks(padded as usize)
            .flat_map(|r| r[..row_bytes as usize].iter().copied())
            .collect()
    }

    fn close_field(actual: f32, expected: f32, half_precision: bool) {
        let tolerance = if half_precision {
            1e-3 + 2e-3 * expected.abs()
        } else {
            1e-5 + 1e-5 * expected.abs()
        };
        assert!(
            actual.is_finite() && (actual - expected).abs() <= tolerance,
            "field {actual} != {expected}, tolerance {tolerance}"
        );
    }

    #[test]
    #[ignore = "requires a real GPU; compares production surface passes with scalar references"]
    fn gpu_surface_fields_and_marching_cubes_match_oracles() {
        use crate::compute::surface_mc::SurfaceMcCompute;
        use crate::scene_store::{AtomGpu, ObjectEntry, SceneStoreLayout};
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .expect("GPU adapter required; do not silently skip");
        eprintln!("Surface oracle adapter: {:?}", adapter.get_info());
        let (device, queue) = pollster::block_on(
            adapter.request_device(&wgpu::DeviceDescriptor {
                required_limits: crate::required_device_limits(&adapter.limits())
                    .expect("GPU must support renderer compute requirements"),
                ..Default::default()
            }),
        )
        .unwrap();
        let layout = SceneStoreLayout::new(&device);
        let density = SurfaceDensityCompute::new(&device, &layout);
        let sdf_compute = SurfaceVdwSdfCompute::new(&device, &layout);
        let morph = SurfaceSesMorphCompute::new(&device);
        let mc = SurfaceMcCompute::new(&device);
        let a = |pos, radius, index| OracleAtom { pos, radius, index };
        let cases = [
            vec![a([0.13, 0.27, -0.19], 1.73, 0)],
            vec![
                a([-3.13, 0.27, -0.19], 1.73, 0),
                a([3.17, -0.11, 0.23], 1.57, 1),
            ],
            vec![
                a([-0.83, 0.27, -0.19], 1.73, 0),
                a([0.91, -0.11, 0.23], 1.57, 1),
            ],
        ];
        let dims = [33, 25, 25];
        let origin = [-7.87, -6.03, -5.99];
        let voxel = 0.497;
        let probe = 1.4;
        let reach = stencil_radius_voxels(probe, voxel) as i32;
        for atoms in cases {
            let object = ObjectEntry {
                atom_count: atoms.len() as u32,
                ..ObjectEntry::zeroed()
            };
            let object_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: None,
                contents: bytemuck::bytes_of(&object),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            let atom_data: Vec<_> = atoms
                .iter()
                .map(|a| AtomGpu {
                    vdw: a.radius,
                    ..AtomGpu::zeroed()
                })
                .collect();
            let coords: Vec<_> = atoms
                .iter()
                .map(|a| [a.pos[0], a.pos[1], a.pos[2], 1.0])
                .collect();
            let atom_buf = make_storage_buffer(&device, "oracle.atoms", &atom_data);
            let coord_buf = make_storage_buffer(&device, "oracle.coords", &coords);
            let dummy = make_storage_buffer(&device, "oracle.unused", &[0u32; 16]);
            let mut entries = vec![
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: object_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: atom_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: coord_buf.as_entire_binding(),
                },
            ];
            for binding in 3..=6 {
                entries.push(wgpu::BindGroupEntry {
                    binding,
                    resource: dummy.as_entire_binding(),
                });
            }
            let scene = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout.bind_group_layout,
                entries: &entries,
            });
            let offsets =
                make_storage_buffer(&device, "oracle.offsets", &[0u32, atoms.len() as u32]);
            let indices = make_storage_buffer(
                &device,
                "oracle.indices",
                &(0..atoms.len() as u32).collect::<Vec<_>>(),
            );
            let accel = SurfaceAccelParams {
                origin,
                cell_size: 32.0,
                dims: [1; 3],
                max_radius: atoms.iter().map(|a| a.radius).fold(0.0, f32::max),
            };
            let backing_dims = dims.map(|d| d + 2);
            let field = make_storage_3d(
                &device,
                "oracle.field",
                wgpu::TextureFormat::Rgba16Float,
                backing_dims,
                wgpu::TextureUsages::empty(),
            );
            let owner = make_storage_3d(
                &device,
                "oracle.owner",
                wgpu::TextureFormat::R32Uint,
                backing_dims,
                wgpu::TextureUsages::empty(),
            );
            let sdf = make_storage_3d(
                &device,
                "oracle.sdf",
                wgpu::TextureFormat::R32Float,
                backing_dims,
                wgpu::TextureUsages::TEXTURE_BINDING,
            );
            let field_view = field.create_view(&Default::default());
            let owner_view = owner.create_view(&Default::default());
            let sdf_view = sdf.create_view(&Default::default());
            // Prime the whole shared backing first. The smaller dispatches
            // must clamp lookup coordinates to their own logical tile.
            for (is_ses, dispatch_dims) in [(true, backing_dims), (false, dims), (true, dims)] {
                let (density_inputs, sdf_inputs, morph_inputs) = build_producer_inputs(
                    &device,
                    is_ses,
                    origin,
                    voxel,
                    dispatch_dims,
                    probe,
                    &field_view,
                    &owner_view,
                    Some(&sdf_view),
                    &offsets,
                    &indices,
                    accel,
                    &density,
                    &sdf_compute,
                    &morph,
                );
                let mut encoder = device.create_command_encoder(&Default::default());
                if let Some(inputs) = density_inputs {
                    density.dispatch(&mut encoder, &scene, 0, &inputs);
                }
                if let Some(inputs) = sdf_inputs {
                    sdf_compute.dispatch(&mut encoder, &scene, 0, &inputs);
                }
                if let Some(inputs) = morph_inputs {
                    morph.dispatch(&mut encoder, &inputs);
                }
                queue.submit([encoder.finish()]);
                if dispatch_dims != dims {
                    continue;
                }
                let field_bytes = read_gpu_texture(&device, &queue, &field, 8, dims);
                let components: Vec<[f32; 4]> = field_bytes
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|p| {
                        std::array::from_fn(|i| {
                            half::f16::from_bits(u16::from_le_bytes([p[2 * i], p[2 * i + 1]]))
                                .to_f32()
                        })
                    })
                    .collect();
                let owner_bytes = read_gpu_texture(&device, &queue, &owner, 4, dims);
                let owners: Vec<_> = owner_bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| u32::from_le_bytes(*p))
                    .collect();
                let sdf_bytes = if is_ses {
                    read_gpu_texture(&device, &queue, &sdf, 4, dims)
                } else {
                    Vec::new()
                };
                let sdf_values: Vec<_> = sdf_bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|p| f32::from_le_bytes(*p))
                    .collect();
                let mut grid = Grid3D {
                    bbox_min: origin,
                    voxel_size: voxel,
                    dims,
                    values: components.iter().map(|c| c[3]).collect(),
                };
                for k in 0..dims[2] {
                    for j in 0..dims[1] {
                        for i in 0..dims[0] {
                            let index = (i + j * dims[0] + k * dims[0] * dims[1]) as usize;
                            let p = grid.position(i, j, k);
                            assert_eq!(owners[index], owner_atom(p, &atoms).unwrap());
                            if is_ses {
                                close_field(sdf_values[index], vdw_sdf(p, &atoms), false);
                                let mut expected = f32::NEG_INFINITY;
                                for dz in -reach..=reach {
                                    for dy in -reach..=reach {
                                        for dx in -reach..=reach {
                                            let d2 = dx * dx + dy * dy + dz * dz;
                                            if (d2 as f32)
                                                > (probe / voxel + 3.0_f32.sqrt()).powi(2)
                                            {
                                                continue;
                                            }
                                            let q = [i, j, k].map(|v| v as i32);
                                            let offset = [dx, dy, dz];
                                            let sample: [u32; 3] = std::array::from_fn(|axis| {
                                                (q[axis] + offset[axis])
                                                    .clamp(0, dims[axis] as i32 - 1)
                                                    as u32
                                            });
                                            let p = grid.position(sample[0], sample[1], sample[2]);
                                            let distance = (d2 as f32).sqrt() * voxel;
                                            expected = expected
                                                .max(vdw_sdf(p, &atoms) - probe.max(distance));
                                        }
                                    }
                                }
                                close_field(
                                    components[index][3],
                                    expected.clamp(-3.0 * voxel, 3.0 * voxel),
                                    true,
                                );
                            } else {
                                close_field(
                                    components[index][3],
                                    sas_density(p, &atoms, probe, SAS_ALPHA),
                                    true,
                                );
                                for axis in 0..3 {
                                    let expected: f32 = atoms
                                        .iter()
                                        .map(|a| {
                                            let r2 = (a.radius + probe).powi(2);
                                            let delta =
                                                std::array::from_fn::<_, 3, _>(|n| p[n] - a.pos[n]);
                                            let d2: f32 = delta.iter().map(|x| x * x).sum();
                                            -2.0 * SAS_ALPHA / r2
                                                * delta[axis]
                                                * (-SAS_ALPHA * d2 / r2).exp()
                                        })
                                        .sum();
                                    close_field(components[index][axis], expected, true);
                                }
                            }
                        }
                    }
                }
                let max_vertices = dims.iter().product::<u32>() * 15;
                let vertices = create_vertex_buffer(&device, max_vertices);
                let counter = create_counter_buffer(&device);
                let iso = if is_ses { 0.0 } else { SAS_ISO };
                let params = McParams {
                    bbox_min: origin,
                    voxel_size: voxel,
                    dims,
                    iso,
                    max_vertices,
                    invert_inside: u32::from(is_ses),
                    emit_lines: 0,
                    _pad1: 0,
                    emit_core_min: [0; 3],
                    _pad2: 0.0,
                    emit_core_max: dims.map(|n| n - 1),
                    _pad3: 0.0,
                };
                let inputs = mc.build_inputs(
                    &device,
                    params,
                    &field_view,
                    &owner_view,
                    &vertices,
                    &counter,
                    &make_storage_buffer(&device, "oracle.overflow", &[0u32]),
                );
                mc.reset_counter(&queue, &counter);
                let mut encoder = device.create_command_encoder(&Default::default());
                mc.dispatch(&mut encoder, &inputs);
                queue.submit([encoder.finish()]);
                let count = u32::from_le_bytes(
                    read_gpu_buffer(&device, &queue, &counter, 4)
                        .try_into()
                        .unwrap(),
                );
                assert!(count > 0 && count <= max_vertices);
                let bytes = read_gpu_buffer(
                    &device,
                    &queue,
                    &vertices,
                    u64::from(count) * SurfaceVertex::SIZE,
                );
                let gpu: Vec<SurfaceVertex> = bytes
                    .as_chunks::<24>()
                    .0
                    .iter()
                    .map(|b| bytemuck::pod_read_unaligned(b))
                    .collect();
                assert!(gpu
                    .iter()
                    .all(|v| v.position.iter().all(|p| p.is_finite())
                        && v.group_id < atoms.len() as u32));
                let gpu_positions: Vec<_> = gpu.iter().map(|v| v.position).collect();
                assert_closed_mesh(&gpu_positions, voxel * 1e-4);
                if atoms.len() == 1 {
                    let point = |[x, y, z]: [f32; 3]| lin_alg::f32::Vec3::new(x, y, z);
                    if is_ses {
                        for &v in &gpu_positions {
                            let radius = (point(v) - point(atoms[0].pos)).magnitude();
                            assert!(
                                (radius - atoms[0].radius).abs() < 0.1 * voxel,
                                "GPU contact radius {radius} vs {}",
                                atoms[0].radius
                            );
                        }
                    }
                    for triangle in gpu_positions.as_chunks::<3>().0 {
                        let [a, b, c] = triangle.map(point);
                        let normal = (b - a).cross(c - a);
                        let outward = (a + b + c) / 3.0 - point(atoms[0].pos);
                        assert!(
                            normal.dot(outward) > 0.0,
                            "single-atom triangle faces inward (SES={is_ses})"
                        );
                    }
                }
                if is_ses && atoms.len() == 1 {
                    // Force both fallback paths and compare against an independently
                    // sampled CPU mesh, including watertightness and vertex count.
                    for stride in [2u32, 4] {
                        let coarse_dims = dims.map(|d| (d - 1) / stride + 1);
                        let mut values = Vec::new();
                        for k in 0..coarse_dims[2] {
                            for j in 0..coarse_dims[1] {
                                for i in 0..coarse_dims[0] {
                                    values.push(-grid.sample(i * stride, j * stride, k * stride));
                                }
                            }
                        }
                        let coarse = Grid3D {
                            bbox_min: origin,
                            voxel_size: voxel * stride as f32,
                            dims: coarse_dims,
                            values,
                        };
                        let (reference, _) = cpu_marching_cubes(&coarse, 0.0);
                        let limit = reference.len() as u32;
                        assert!(limit > 0 && limit < count);
                        // Only the left core has a tight capacity. Both cores
                        // must switch lattices together across their shared face.
                        let overflow = make_storage_buffer(&device, "oracle.retry", &[0u32]);
                        let mut encoder = device.create_command_encoder(&Default::default());
                        let mut chunks = Vec::new();
                        for left in [true, false] {
                            let mut bounds = params;
                            let split = if stride == 2 { 17 } else { 18 };
                            let start = if left { 0 } else { 8 };
                            bounds.bbox_min[0] += start as f32 * voxel;
                            bounds.dims[0] = 25;
                            bounds.emit_core_min[0] = if left { 0 } else { split - start };
                            bounds.emit_core_max[0] = if left { split } else { 24 };
                            if left {
                                bounds.max_vertices = limit;
                            }
                            let (_, sdf, mask) = build_producer_inputs(
                                &device,
                                true,
                                bounds.bbox_min,
                                voxel,
                                bounds.dims,
                                probe,
                                &field_view,
                                &owner_view,
                                Some(&sdf_view),
                                &offsets,
                                &indices,
                                accel,
                                &density,
                                &sdf_compute,
                                &morph,
                            );
                            let sdf = sdf.unwrap();
                            let mask = mask.unwrap();
                            sdf_compute.record(&mut encoder, &scene, 0, &sdf, None);
                            morph.record(&mut encoder, &mask, None);
                            let verts = create_vertex_buffer(&device, bounds.max_vertices);
                            let counts = create_counter_buffer(&device);
                            let inputs = mc.build_inputs(
                                &device,
                                bounds,
                                &field_view,
                                &owner_view,
                                &verts,
                                &counts,
                                &overflow,
                            );
                            mc.reset_counter(&queue, &counts);
                            mc.dispatch(&mut encoder, &inputs);
                            chunks.push((verts, counts, inputs, sdf, mask));
                        }
                        let args = create_retry_dispatch_args(&device);
                        for (i, (_, counts, inputs, sdf, mask)) in chunks.iter().rev().enumerate() {
                            mc.prepare_retry(&mut encoder, inputs, counts, &args);
                            if i > 0 {
                                sdf_compute.record(&mut encoder, &scene, 0, sdf, Some(&args));
                                morph.record(&mut encoder, mask, Some(&args));
                            }
                            mc.retry(&mut encoder, inputs, &args);
                        }
                        queue.submit([encoder.finish()]);
                        let mut points = Vec::new();
                        for (verts, counts, _, _, _) in chunks {
                            let emitted = u32::from_le_bytes(
                                read_gpu_buffer(&device, &queue, &counts, 4)
                                    .try_into()
                                    .unwrap(),
                            );
                            let bytes = read_gpu_buffer(
                                &device,
                                &queue,
                                &verts,
                                u64::from(emitted) * SurfaceVertex::SIZE,
                            );
                            points.extend(bytes.as_chunks::<24>().0.iter().map(|b| {
                                bytemuck::pod_read_unaligned::<SurfaceVertex>(b).position
                            }));
                        }
                        assert_eq!(points.len(), reference.len());
                        assert_closed_mesh(&points, voxel * 1e-4);
                        let both: Vec<_> = reference.iter().chain(&points).copied().collect();
                        let welded = weld_vertices(&both, voxel * 1e-4);
                        let (expected, actual) = welded.split_at(reference.len());
                        let mut expected = expected.to_vec();
                        let mut actual = actual.to_vec();
                        expected.sort_unstable();
                        actual.sort_unstable();
                        assert_eq!(expected, actual, "fallback changed the coarse geometry");
                    }
                }
                if is_ses {
                    for value in &mut grid.values {
                        *value = -*value;
                    }
                }
                let (cpu, _) = cpu_marching_cubes(&grid, iso);
                assert_eq!(cpu.len(), gpu_positions.len());
                let joined: Vec<_> = cpu.iter().chain(&gpu_positions).copied().collect();
                let ids = weld_vertices(&joined, voxel * 1e-4);
                let triangles = |ids: &[usize]| {
                    let mut triangles: Vec<_> = ids
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|tri| {
                            let mut tri = *tri;
                            // Cyclic rotations preserve winding; sorting all three
                            // vertices would hide an inside-out GPU triangle.
                            let first = tri.iter().enumerate().min_by_key(|(_, id)| *id).unwrap().0;
                            tri.rotate_left(first);
                            tri
                        })
                        .collect();
                    triangles.sort();
                    triangles
                };
                assert_eq!(
                    triangles(&ids[..cpu.len()]),
                    triangles(&ids[cpu.len()..]),
                    "MC triangle geometry or winding differs (SES={is_ses})"
                );
            }
            // Exercise real bin construction and neighboring-cell lookup independently
            // of the untruncated one-cell mathematical reference above.
            let prep = SurfaceBuildPrep {
                bbox_min: origin,
                dims,
                voxel_size: voxel,
                emit_core_min: [0; 3],
                emit_core_max: dims.map(|n| n - 1),
                n_kept: atoms.len(),
                coord_hash: 0,
                max_radius: atoms.iter().map(|a| a.radius).fold(0.0, f32::max),
                atoms: atoms
                    .iter()
                    .map(|a| SurfaceAccelAtom {
                        local_id: a.index,
                        pos: a.pos,
                    })
                    .collect(),
            };
            let accel = build_surface_accel(&prep, probe);
            assert!(accel.params.dims.iter().any(|&d| d > 1));
            let offsets = make_storage_buffer(&device, "oracle.real_offsets", &accel.offsets);
            let indices = make_storage_buffer(&device, "oracle.real_indices", &accel.indices);
            let (_, sdf_inputs, morph_inputs) = build_producer_inputs(
                &device,
                true,
                origin,
                voxel,
                dims,
                probe,
                &field_view,
                &owner_view,
                Some(&sdf_view),
                &offsets,
                &indices,
                accel.params,
                &density,
                &sdf_compute,
                &morph,
            );
            let mut ses_encoder = device.create_command_encoder(&Default::default());
            sdf_compute.dispatch(&mut ses_encoder, &scene, 0, &sdf_inputs.unwrap());
            morph.dispatch(&mut ses_encoder, &morph_inputs.unwrap());
            queue.submit([ses_encoder.finish()]);
            let ses_bytes = read_gpu_texture(&device, &queue, &field, 8, dims);
            for k in 0..dims[2] {
                for j in 0..dims[1] {
                    for i in 0..dims[0] {
                        let point = [
                            origin[0] + i as f32 * voxel,
                            origin[1] + j as f32 * voxel,
                            origin[2] + k as f32 * voxel,
                        ];
                        if vdw_sdf(point, &atoms).abs() > voxel {
                            continue;
                        }
                        let index = (i + j * dims[0] + k * dims[0] * dims[1]) as usize;
                        let actual = half::f16::from_bits(u16::from_le_bytes(
                            ses_bytes[8 * index + 6..8 * index + 8].try_into().unwrap(),
                        ))
                        .to_f32();
                        let expected =
                            connolly_ses_field(point, &atoms, probe, reach as u32, voxel);
                        assert!(
                            (actual - expected).abs() < 0.05 * voxel,
                            "real-bin SES near contact: {actual} vs {expected}"
                        );
                    }
                }
            }
            let (inputs, _, _) = build_producer_inputs(
                &device,
                false,
                origin,
                voxel,
                dims,
                probe,
                &field_view,
                &owner_view,
                Some(&sdf_view),
                &offsets,
                &indices,
                accel.params,
                &density,
                &sdf_compute,
                &morph,
            );
            let mut encoder = device.create_command_encoder(&Default::default());
            density.dispatch(&mut encoder, &scene, 0, &inputs.unwrap());
            queue.submit([encoder.finish()]);
            let bytes = read_gpu_texture(&device, &queue, &field, 8, dims);
            let owner_bytes = read_gpu_texture(&device, &queue, &owner, 4, dims);
            let mut covered_cells = std::collections::BTreeSet::new();
            for k in 0..dims[2] {
                for j in 0..dims[1] {
                    for i in 0..dims[0] {
                        let p = [
                            origin[0] + i as f32 * voxel,
                            origin[1] + j as f32 * voxel,
                            origin[2] + k as f32 * voxel,
                        ];
                        let cell = accel_cell_for_point(
                            origin,
                            accel.params.cell_size,
                            accel.params.dims,
                            p,
                        );
                        if !atoms.iter().all(|a| {
                            let atom_cell = accel_cell_for_point(
                                origin,
                                accel.params.cell_size,
                                accel.params.dims,
                                a.pos,
                            );
                            (0..3).all(|axis| cell[axis].abs_diff(atom_cell[axis]) <= 1)
                        }) {
                            continue;
                        }
                        let index = (i + j * dims[0] + k * dims[0] * dims[1]) as usize;
                        let actual = half::f16::from_bits(u16::from_le_bytes(
                            bytes[index * 8 + 6..index * 8 + 8].try_into().unwrap(),
                        ))
                        .to_f32();
                        close_field(actual, sas_density(p, &atoms, probe, SAS_ALPHA), true);
                        assert_eq!(
                            u32::from_le_bytes(
                                owner_bytes[index * 4..index * 4 + 4].try_into().unwrap()
                            ),
                            owner_atom(p, &atoms).unwrap()
                        );
                        covered_cells.insert(cell);
                    }
                }
            }
            assert!(
                covered_cells.len() > 1,
                "acceleration parity must cross cell boundaries"
            );
        }
    }

    #[test]
    fn voxel_size_quality_curve() {
        assert!((voxel_size_for_quality(0, SceneLod::Auto) - 1.0).abs() < 1e-6);
        assert!((voxel_size_for_quality(1, SceneLod::Auto) - 1.0).abs() < 1e-6);
        assert!((voxel_size_for_quality(2, SceneLod::Auto) - 0.5).abs() < 1e-6);
        assert!((voxel_size_for_quality(3, SceneLod::Auto) - (1.0 / 3.0)).abs() < 1e-6);
        assert!((voxel_size_for_quality(99, SceneLod::Auto) - (1.0 / 6.0)).abs() < 1e-6);
        assert!((voxel_size_for_quality(6, SceneLod::Minimum) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn solvent_setting_follows_pymol_semantics() {
        // PyMOL: surface_solvent=on means solvent-accessible surface (SAS).
        assert!(!solvent_setting_to_is_ses(true));
        // PyMOL default/off means solvent-excluded molecular surface (SES).
        assert!(solvent_setting_to_is_ses(false));
    }

    #[test]
    fn large_grid_increases_voxel_instead_of_clamping_extent() {
        let lo = [0.0, 0.0, 0.0];
        let hi = [420.0, 260.0, 180.0];
        let max_radius = 2.0;
        let probe = 1.4;
        let requested = 0.5;
        let (bbox_min, dims, voxel) = grid_layout_from_bounds(lo, hi, max_radius, probe, requested);

        assert!(dims.iter().all(|&d| d <= MAX_DIM));
        assert!(voxel > requested);
        for k in 0..3 {
            let covered_max = bbox_min[k] + (dims[k] - 1) as f32 * voxel;
            assert!(bbox_min[k] <= lo[k] - max_radius - probe);
            assert!(
                covered_max >= hi[k] + max_radius + probe,
                "axis {k}: covered {covered_max}, expected at least {}",
                hi[k] + max_radius + probe
            );
        }
    }

    #[test]
    fn three_j3q_sized_domain_tiles_to_improve_voxel_quality() {
        let atom_set = SurfaceAtomSet {
            lo: [80.000, 28.094, 100.111],
            hi: [846.690, 1105.052, 897.788],
            max_radius: 2.0,
            atoms: vec![
                SurfaceAccelAtom {
                    local_id: 0,
                    pos: [80.000, 28.094, 100.111],
                },
                SurfaceAccelAtom {
                    local_id: 1,
                    pos: [846.690, 1105.052, 897.788],
                },
            ],
        };
        let probe = 1.4;
        let requested = 1.0;
        let (_, _, monolithic_voxel) = grid_layout_from_bounds(
            atom_set.lo,
            atom_set.hi,
            atom_set.max_radius,
            probe,
            requested,
        );

        let tiles = prepare_surface_builds_from_atom_set(&atom_set, probe, requested);

        assert!(monolithic_voxel > SURFACE_TILE_TRIGGER_VOXEL_SIZE);
        assert!(tiles.len() > 1);
        assert!(tiles.iter().all(|tile| tile.voxel_size <= 1.8));
    }

    #[test]
    fn three_j3q_tiled_surface_uses_per_tile_draw_budget() {
        let atom_set = SurfaceAtomSet {
            lo: [80.000, 28.094, 100.111],
            hi: [846.690, 1105.052, 897.788],
            max_radius: 2.0,
            atoms: vec![
                SurfaceAccelAtom {
                    local_id: 0,
                    pos: [80.000, 28.094, 100.111],
                },
                SurfaceAccelAtom {
                    local_id: 1,
                    pos: [846.690, 1105.052, 897.788],
                },
            ],
        };
        let tiles = prepare_surface_builds_from_atom_set(&atom_set, 1.4, 1.0);
        let capacities: Vec<u32> = tiles
            .iter()
            .map(|tile| max_vertices_for_tile(SurfaceMode::Surface, tile))
            .collect();

        assert!(capacities.len() > 1);
        assert!(capacities.iter().all(|&capacity| capacity <= MAX_VERTICES));
        assert!(
            capacities
                .iter()
                .map(|&capacity| capacity as u64)
                .sum::<u64>()
                > MAX_VERTICES as u64
        );
    }

    #[test]
    fn surface_tile_geoms_match_build_prep_dimensions() {
        let base_atom_set = SurfaceAtomSet {
            lo: [80.000, 28.094, 100.111],
            hi: [846.690, 1105.052, 897.788],
            max_radius: 2.0,
            atoms: vec![
                SurfaceAccelAtom {
                    local_id: 0,
                    pos: [80.000, 28.094, 100.111],
                },
                SurfaceAccelAtom {
                    local_id: 1,
                    pos: [846.690, 1105.052, 897.788],
                },
            ],
        };
        let probe = 1.4;
        let requested = 1.0;
        let base_tiles = surface_tile_geoms(&base_atom_set, probe, requested);

        let mut atoms = base_atom_set.atoms.clone();
        atoms.extend(base_tiles.iter().enumerate().map(|(i, tile)| {
            let pos = std::array::from_fn(|i| {
                tile.bbox_min[i]
                    + (tile.emit_core_min[i] + tile.emit_core_max[i]) as f32 * 0.5 * tile.voxel_size
            });
            SurfaceAccelAtom {
                local_id: (i + 2) as u32,
                pos,
            }
        }));
        let atom_set = SurfaceAtomSet {
            atoms,
            ..base_atom_set
        };

        let geoms = surface_tile_geoms(&atom_set, probe, requested);
        let preps = prepare_surface_builds_from_atom_set(&atom_set, probe, requested);

        assert_eq!(geoms.len(), preps.len());
        for (geom, prep) in geoms.iter().zip(preps.iter()) {
            assert_eq!(geom.bbox_min, prep.bbox_min);
            assert_eq!(geom.dims, prep.dims);
            assert_eq!(geom.voxel_size, prep.voxel_size);
            assert_eq!(geom.emit_core_min, prep.emit_core_min);
            assert_eq!(geom.emit_core_max, prep.emit_core_max);
        }
    }

    #[test]
    fn seven_kp3_sized_domain_stays_single_grid() {
        let atom_set = SurfaceAtomSet {
            lo: [-137.129, -137.129, -137.129],
            hi: [137.129, 137.129, 137.129],
            max_radius: 2.0,
            atoms: vec![
                SurfaceAccelAtom {
                    local_id: 0,
                    pos: [-137.129, -137.129, -137.129],
                },
                SurfaceAccelAtom {
                    local_id: 1,
                    pos: [137.129, 137.129, 137.129],
                },
            ],
        };
        let tiles = prepare_surface_builds_from_atom_set(&atom_set, 1.4, 1.0);

        assert_eq!(tiles.len(), 1);
        let tile = &tiles[0];
        assert_eq!(tile.emit_core_min, [0; 3]);
        assert_eq!(tile.emit_core_max, tile.dims.map(|n| n - 1));
    }

    #[test]
    fn seven_kp3_untiled_surface_uses_one_draw_budget() {
        let atom_set = SurfaceAtomSet {
            lo: [-137.129, -137.129, -137.129],
            hi: [137.129, 137.129, 137.129],
            max_radius: 2.0,
            atoms: vec![
                SurfaceAccelAtom {
                    local_id: 0,
                    pos: [-137.129, -137.129, -137.129],
                },
                SurfaceAccelAtom {
                    local_id: 1,
                    pos: [137.129, 137.129, 137.129],
                },
            ],
        };
        let tiles = prepare_surface_builds_from_atom_set(&atom_set, 1.4, 1.0);

        assert_eq!(tiles.len(), 1);
        assert!(max_vertices_for_tile(SurfaceMode::Surface, &tiles[0]) <= MAX_VERTICES);
    }

    #[test]
    fn surface_geometry_fast_path_reuses_on_non_surface_rep_dirty() {
        let sig = BuildSignature {
            settings_hash: 7,
            parts_hash: 11,
        };

        assert!(can_reuse_surface_geometry(
            DirtyFlags::REPS,
            true,
            Some(sig),
            sig.settings_hash
        ));
        assert!(can_reuse_surface_geometry(
            DirtyFlags::REPS | DirtyFlags::VISIBILITY,
            true,
            Some(sig),
            sig.settings_hash
        ));
    }

    #[test]
    fn surface_geometry_fast_path_rebuilds_for_geometry_or_settings_dirty() {
        let sig = BuildSignature {
            settings_hash: 7,
            parts_hash: 11,
        };

        for dirty in [DirtyFlags::COORDS, DirtyFlags::TOPOLOGY, DirtyFlags::LOD] {
            assert!(!can_reuse_surface_geometry(
                dirty,
                true,
                Some(sig),
                sig.settings_hash
            ));
        }
        assert!(!can_reuse_surface_geometry(
            DirtyFlags::REPS,
            true,
            Some(sig),
            sig.settings_hash + 1
        ));
        assert!(!can_reuse_surface_geometry(
            DirtyFlags::REPS,
            false,
            Some(sig),
            sig.settings_hash
        ));
        assert!(!can_reuse_surface_geometry(
            DirtyFlags::REPS,
            true,
            None,
            sig.settings_hash
        ));
    }

    #[test]
    fn surface_accel_bins_preserve_object_local_atom_ids() {
        let prep = SurfaceBuildPrep {
            bbox_min: [0.0, 0.0, 0.0],
            dims: [16, 16, 16],
            voxel_size: 1.0,
            emit_core_min: [0; 3],
            emit_core_max: [15; 3],
            n_kept: 2,
            coord_hash: 0,
            max_radius: 1.5,
            atoms: vec![
                SurfaceAccelAtom {
                    local_id: 7,
                    pos: [1.0, 1.0, 1.0],
                },
                SurfaceAccelAtom {
                    local_id: 11,
                    pos: [12.0, 1.0, 1.0],
                },
            ],
        };
        let accel = build_surface_accel(&prep, 1.4);

        assert_eq!(accel.indices.len(), 2);
        assert!(accel.indices.contains(&7));
        assert!(accel.indices.contains(&11));
        assert_eq!(accel.offsets.first().copied(), Some(0));
        assert_eq!(accel.offsets.last().copied(), Some(2));
    }

    #[test]
    fn surface_mode_filters_atom_classes_and_visibility() {
        let mut protein = Atom::new("CA", patinae_mol::Element::Carbon);
        protein.state.flags = patinae_mol::AtomFlags::PROTEIN | patinae_mol::AtomFlags::POLYMER;
        protein.repr.visible_reps = RepMask::SURFACE;
        let mut hydrogen = Atom::new("H", patinae_mol::Element::Hydrogen);
        hydrogen.repr.visible_reps = RepMask::SURFACE;
        let mut hidden_carbon = Atom::new("C", patinae_mol::Element::Carbon);
        hidden_carbon.repr.visible_reps = RepMask::NONE;

        assert!(atom_matches_surface_mode(
            &protein,
            SettingSurfaceMode::Normal,
            RepMask::SURFACE
        ));
        assert!(!atom_matches_surface_mode(
            &hydrogen,
            SettingSurfaceMode::Normal,
            RepMask::SURFACE
        ));
        assert!(!atom_matches_surface_mode(
            &hydrogen,
            SettingSurfaceMode::Heavy,
            RepMask::SURFACE
        ));
        assert!(atom_matches_surface_mode(
            &protein,
            SettingSurfaceMode::VisibleHeavy,
            RepMask::SURFACE
        ));
        assert!(!atom_matches_surface_mode(
            &hidden_carbon,
            SettingSurfaceMode::Visible,
            RepMask::SURFACE
        ));
    }

    #[test]
    fn surface_part_hash_distinguishes_individual_chain_builds() {
        let one_tile = SurfaceBuildPrep {
            bbox_min: [0.0, 0.0, 0.0],
            dims: [8, 8, 8],
            voxel_size: 1.0,
            emit_core_min: [0; 3],
            emit_core_max: [7; 3],
            n_kept: 2,
            coord_hash: 11,
            max_radius: 1.5,
            atoms: Vec::new(),
        };
        let one_part = vec![vec![one_tile.clone()]];
        let two_parts = vec![
            vec![SurfaceBuildPrep {
                coord_hash: 7,
                n_kept: 1,
                ..one_tile.clone()
            }],
            vec![SurfaceBuildPrep {
                coord_hash: 13,
                n_kept: 1,
                ..one_tile
            }],
        ];

        assert_ne!(
            surface_parts_hash(&one_part),
            surface_parts_hash(&two_parts)
        );
    }

    #[test]
    fn mesh_draw_policy_uses_overlay_without_shadow() {
        assert_eq!(SurfaceMode::Mesh.draw_phase(true), DrawPhase::FastOverlay);
        assert_eq!(SurfaceMode::Mesh.draw_phase(false), DrawPhase::Wboit);
        assert!(!SurfaceMode::Mesh.casts_shadow(true));
        assert!(!SurfaceMode::Mesh.casts_shadow(false));

        assert_eq!(SurfaceMode::Surface.draw_phase(true), DrawPhase::Opaque);
        assert_eq!(SurfaceMode::Surface.draw_phase(false), DrawPhase::Wboit);
        assert!(SurfaceMode::Surface.casts_shadow(true));
        assert!(!SurfaceMode::Surface.casts_shadow(false));
    }
}

#[cfg(test)]
use self::mc_tables::{CORNER_OFFSETS, EDGE_TABLE, EDGE_VERTICES, TRI_COUNT, TRI_TABLE};

#[cfg(test)]
use std::f32::consts::PI;

#[cfg(test)]
/// A single atom contribution. Mirrors what the GPU `SurfaceAtom` SSBO entry
/// will look like; staying parallel keeps the oracle a drop-in reference.
#[derive(Debug, Clone, Copy, PartialEq)]
struct OracleAtom {
    pub pos: [f32; 3],
    pub radius: f32,
    pub index: u32,
}

#[cfg(test)]
/// Cubic voxel grid with one scalar per voxel. `values[i + j*nx + k*nx*ny]`
/// is the sample at world-space position
/// `bbox_min + voxel_size * (i, j, k)`.
#[derive(Debug, Clone)]
struct Grid3D {
    pub bbox_min: [f32; 3],
    pub voxel_size: f32,
    pub dims: [u32; 3],
    pub values: Vec<f32>,
}

#[cfg(test)]
impl Grid3D {
    pub fn voxel_count(&self) -> usize {
        (self.dims[0] * self.dims[1] * self.dims[2]) as usize
    }

    pub fn position(&self, i: u32, j: u32, k: u32) -> [f32; 3] {
        [
            self.bbox_min[0] + self.voxel_size * i as f32,
            self.bbox_min[1] + self.voxel_size * j as f32,
            self.bbox_min[2] + self.voxel_size * k as f32,
        ]
    }

    pub fn sample(&self, i: u32, j: u32, k: u32) -> f32 {
        let nx = self.dims[0] as usize;
        let ny = self.dims[1] as usize;
        self.values[i as usize + j as usize * nx + k as usize * nx * ny]
    }
}

#[cfg(test)]
/// Pad each axis by `r_max + probe + 2 voxels` so Gaussian tails of edge
/// atoms are fully captured.
fn build_grid_layout(
    atoms: &[OracleAtom],
    probe: f32,
    voxel_size: f32,
) -> Option<([f32; 3], [u32; 3])> {
    if atoms.is_empty() {
        return None;
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    let mut r_max = 0.0_f32;
    for a in atoms {
        for k in 0..3 {
            min[k] = min[k].min(a.pos[k]);
            max[k] = max[k].max(a.pos[k]);
        }
        r_max = r_max.max(a.radius);
    }
    let pad = r_max + probe + 2.0 * voxel_size;
    let bbox_min = [min[0] - pad, min[1] - pad, min[2] - pad];
    let dims = [
        (((max[0] - min[0] + 2.0 * pad) / voxel_size).ceil() as u32).max(2),
        (((max[1] - min[1] + 2.0 * pad) / voxel_size).ceil() as u32).max(2),
        (((max[2] - min[2] + 2.0 * pad) / voxel_size).ceil() as u32).max(2),
    ];
    Some((bbox_min, dims))
}

#[cfg(test)]
/// SAS density at `point`. `α` is typically [`SAS_ALPHA`] (4.0).
fn sas_density(point: [f32; 3], atoms: &[OracleAtom], probe: f32, alpha: f32) -> f32 {
    let mut sum = 0.0_f32;
    for a in atoms {
        let dx = point[0] - a.pos[0];
        let dy = point[1] - a.pos[1];
        let dz = point[2] - a.pos[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        let r_eff = a.radius + probe;
        if r_eff <= 0.0 {
            continue;
        }
        sum += (-alpha * d2 / (r_eff * r_eff)).exp();
    }
    sum
}

#[cfg(test)]
/// Signed distance to the union of vdW spheres: `f(x) = min_a(|x - c_a| - r_a)`.
/// Negative inside, positive outside.
fn vdw_sdf(point: [f32; 3], atoms: &[OracleAtom]) -> f32 {
    let mut best = f32::INFINITY;
    for a in atoms {
        let dx = point[0] - a.pos[0];
        let dy = point[1] - a.pos[1];
        let dz = point[2] - a.pos[2];
        let d = (dx * dx + dy * dy + dz * dz).sqrt() - a.radius;
        if d < best {
            best = d;
        }
    }
    best
}

#[cfg(test)]
/// Discrete lower bound on the physical probe-ball maximum of the vdW field.
fn connolly_ses_field(
    point: [f32; 3],
    atoms: &[OracleAtom],
    probe: f32,
    stencil_radius_voxels: u32,
    voxel_size: f32,
) -> f32 {
    let r = stencil_radius_voxels as i32;
    let r2 = (probe / voxel_size + 3.0_f32.sqrt()).powi(2);
    let mut best = f32::NEG_INFINITY;
    for dk in -r..=r {
        for dj in -r..=r {
            for di in -r..=r {
                let d2 = (di * di + dj * dj + dk * dk) as f32;
                if d2 > r2 {
                    continue;
                }
                let y = [
                    point[0] + di as f32 * voxel_size,
                    point[1] + dj as f32 * voxel_size,
                    point[2] + dk as f32 * voxel_size,
                ];
                let v = vdw_sdf(y, atoms) - probe.max(d2.sqrt() * voxel_size);
                if v > best {
                    best = v;
                }
            }
        }
    }
    best
}

#[cfg(test)]
/// Index of the closest atom (Euclidean distance to centre, ignoring radius).
/// Used to assign per-voxel `owner_atom_index` in the density grid.
fn owner_atom(point: [f32; 3], atoms: &[OracleAtom]) -> Option<u32> {
    let mut best = f32::INFINITY;
    let mut owner = None;
    for a in atoms {
        let dx = point[0] - a.pos[0];
        let dy = point[1] - a.pos[1];
        let dz = point[2] - a.pos[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        if d2 < best {
            best = d2;
            owner = Some(a.index);
        }
    }
    owner
}

#[cfg(test)]
/// Build a SAS density grid by direct N×V evaluation. O(atoms × voxels) — only
/// for tests / oracles.
fn build_sas_grid(atoms: &[OracleAtom], probe: f32, voxel_size: f32) -> Option<Grid3D> {
    let (bbox_min, dims) = build_grid_layout(atoms, probe, voxel_size)?;
    let total = (dims[0] * dims[1] * dims[2]) as usize;
    let mut values = vec![0.0_f32; total];
    let nx = dims[0] as usize;
    let ny = dims[1] as usize;
    for k in 0..dims[2] {
        for j in 0..dims[1] {
            for i in 0..dims[0] {
                let p = [
                    bbox_min[0] + voxel_size * i as f32,
                    bbox_min[1] + voxel_size * j as f32,
                    bbox_min[2] + voxel_size * k as f32,
                ];
                values[i as usize + j as usize * nx + k as usize * nx * ny] =
                    sas_density(p, atoms, probe, SAS_ALPHA);
            }
        }
    }
    Some(Grid3D {
        bbox_min,
        voxel_size,
        dims,
        values,
    })
}

#[cfg(test)]
/// Build a vdW-SDF grid (negative inside spheres). For SES, threshold at
/// `iso = -probe`: voxels with `sdf < -probe` are inside the SES surface.
fn build_vdw_sdf_grid(atoms: &[OracleAtom], probe: f32, voxel_size: f32) -> Option<Grid3D> {
    let (bbox_min, dims) = build_grid_layout(atoms, probe, voxel_size)?;
    let total = (dims[0] * dims[1] * dims[2]) as usize;
    let mut values = vec![0.0_f32; total];
    let nx = dims[0] as usize;
    let ny = dims[1] as usize;
    for k in 0..dims[2] {
        for j in 0..dims[1] {
            for i in 0..dims[0] {
                let p = [
                    bbox_min[0] + voxel_size * i as f32,
                    bbox_min[1] + voxel_size * j as f32,
                    bbox_min[2] + voxel_size * k as f32,
                ];
                values[i as usize + j as usize * nx + k as usize * nx * ny] = vdw_sdf(p, atoms);
            }
        }
    }
    Some(Grid3D {
        bbox_min,
        voxel_size,
        dims,
        values,
    })
}

#[cfg(test)]
/// Discretised volume estimate: voxel_size³ × (count of voxels with value
/// satisfying `inside_predicate`). Used by the volume-conservation tests to
/// check density-iso conventions don't drift.
fn discretised_volume<F: Fn(f32) -> bool>(grid: &Grid3D, inside: F) -> f32 {
    let v = grid.voxel_size;
    let n = grid.values.iter().filter(|&&val| inside(val)).count();
    n as f32 * v * v * v
}

#[cfg(test)]
/// Standard marching cubes against a scalar grid. Returns `(positions, indices)`
/// — vertices are *not* deduplicated across adjacent voxels (the GPU pass uses
/// an atomic counter and emits triangles directly; the oracle mirrors that).
///
/// **Convention.** A corner is *inside* when `value >= iso`. This matches the
/// WGSL classify pass; `TRI_TABLE` is read with reversed per-triangle slot
/// order to compensate for Bourke's opposite convention (see `mc_tables`).
fn cpu_marching_cubes(grid: &Grid3D, iso: f32) -> (Vec<[f32; 3]>, Vec<u32>) {
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    if grid.dims[0] < 2 || grid.dims[1] < 2 || grid.dims[2] < 2 {
        return (positions, indices);
    }

    for cz in 0..grid.dims[2] - 1 {
        for cy in 0..grid.dims[1] - 1 {
            for cx in 0..grid.dims[0] - 1 {
                // Read 8 corner samples + positions.
                let mut corner_val = [0.0_f32; 8];
                let mut corner_pos = [[0.0_f32; 3]; 8];
                let mut case_idx = 0_usize;
                for (c, off) in CORNER_OFFSETS.iter().enumerate() {
                    let i = cx + off[0];
                    let j = cy + off[1];
                    let k = cz + off[2];
                    let v = grid.sample(i, j, k);
                    corner_val[c] = v;
                    corner_pos[c] = grid.position(i, j, k);
                    if v >= iso {
                        case_idx |= 1 << c;
                    }
                }

                let edge_mask = EDGE_TABLE[case_idx];
                if edge_mask == 0 {
                    continue;
                }

                // Interpolate vertex on each crossed edge.
                let mut edge_vert = [[0.0_f32; 3]; 12];
                for e in 0..12 {
                    if edge_mask & (1 << e) == 0 {
                        continue;
                    }
                    let [a, b] = EDGE_VERTICES[e];
                    let va = corner_val[a as usize];
                    let vb = corner_val[b as usize];
                    let denom = vb - va;
                    let t = if denom.abs() > 1e-6 {
                        ((iso - va) / denom).clamp(0.0, 1.0)
                    } else {
                        0.5
                    };
                    let pa = corner_pos[a as usize];
                    let pb = corner_pos[b as usize];
                    edge_vert[e] = [
                        pa[0] + t * (pb[0] - pa[0]),
                        pa[1] + t * (pb[1] - pa[1]),
                        pa[2] + t * (pb[2] - pa[2]),
                    ];
                }

                let n_tri = TRI_COUNT[case_idx] as usize;
                let row = &TRI_TABLE[case_idx];
                for t in 0..n_tri {
                    // Reversed slot order to compensate for Bourke's opposite
                    // inside/outside convention — emits CCW with our `>=` rule.
                    for slot in 0..3 {
                        let edge_id = row[3 * t + (2 - slot)] as usize;
                        positions.push(edge_vert[edge_id]);
                        indices.push((indices.len()) as u32);
                    }
                }
            }
        }
    }

    (positions, indices)
}

#[cfg(test)]
fn atom(pos: [f32; 3], radius: f32, index: u32) -> OracleAtom {
    OracleAtom { pos, radius, index }
}

#[test]
fn isolated_atom_density_at_centre_is_one() {
    let a = [atom([0.0, 0.0, 0.0], 1.5, 0)];
    let d = sas_density([0.0, 0.0, 0.0], &a, 1.4, SAS_ALPHA);
    assert!((d - 1.0).abs() < 1e-6, "ρ(0) = {d}, expected 1.0");
}

#[test]
fn isolated_atom_density_at_r_eff_is_iso() {
    // At distance r_eff from the centre, density = exp(-α) = SAS_ISO.
    let r = 1.5;
    let probe = 1.4;
    let r_eff = r + probe;
    let a = [atom([0.0, 0.0, 0.0], r, 0)];
    let d = sas_density([r_eff, 0.0, 0.0], &a, probe, SAS_ALPHA);
    assert!(
        (d - SAS_ISO).abs() < 1e-6,
        "ρ(r_eff) = {d}, expected SAS_ISO = {SAS_ISO}"
    );
}

#[test]
fn isolated_atom_volume_within_5pct() {
    // Build a SAS grid for a single atom and integrate by counting voxels
    // with density >= SAS_ISO. Should match (4/3)π(r+probe)³ within ±5 %
    // (discretisation error dominates).
    let r: f32 = 1.5;
    let probe: f32 = 1.4;
    let r_eff = r + probe;
    let analytical = (4.0 / 3.0) * PI * r_eff.powi(3);

    let voxel = 0.20;
    let atoms = vec![atom([0.0, 0.0, 0.0], r, 0)];
    let grid = build_sas_grid(&atoms, probe, voxel).unwrap();
    let measured = discretised_volume(&grid, |v| v >= SAS_ISO);
    let err = (measured - analytical).abs() / analytical;
    assert!(
        err < 0.05,
        "single-atom SAS volume {measured} vs analytical {analytical} (err = {err:.4})"
    );
}

#[test]
fn well_separated_atoms_volume_is_additive() {
    // Two atoms 12 Å apart — far enough that Gaussian tails don't lift the
    // midpoint above iso. Combined volume should be ~2× single, ±10 %.
    let r: f32 = 1.5;
    let probe: f32 = 1.4;
    let r_eff = r + probe;
    let single_vol = (4.0 / 3.0) * PI * r_eff.powi(3);

    let voxel = 0.25;
    let atoms = vec![atom([-6.0, 0.0, 0.0], r, 0), atom([6.0, 0.0, 0.0], r, 1)];
    let grid = build_sas_grid(&atoms, probe, voxel).unwrap();
    let measured = discretised_volume(&grid, |v| v >= SAS_ISO);
    let expected = 2.0 * single_vol;
    let err = (measured - expected).abs() / expected;
    assert!(
        err < 0.10,
        "two-atom SAS volume {measured} vs 2×single {expected} (err = {err:.4})"
    );

    // And the midpoint really is below iso.
    let mid = sas_density([0.0, 0.0, 0.0], &atoms, probe, SAS_ALPHA);
    assert!(mid < SAS_ISO, "midpoint density {mid} ≥ iso {SAS_ISO}");
}

#[test]
fn isolated_atom_contact_radius_survives_fractional_probe_steps() {
    let atoms = [atom([0.13, -0.21, 0.41], 1.7, 0)];
    let probe = 1.4;
    for step in [0.25, 0.5, 1.0, 2.54] {
        let reach = stencil_radius_voxels(probe, step);
        for i in 0..128 {
            let z = 1.0 - (2 * i + 1) as f32 / 128.0;
            let angle = i as f32 * 2.3999631;
            let r = (1.0 - z * z).sqrt();
            let dir = [r * angle.cos(), r * angle.sin(), z];
            let contact =
                std::array::from_fn(|axis| atoms[0].pos[axis] + atoms[0].radius * dir[axis]);
            let field = connolly_ses_field(contact, &atoms, probe, reach, step);
            assert!(
                field.abs() < 0.06 * step,
                "dir={dir:?} step={step} field={field}"
            );
        }
    }
}

#[test]
fn connolly_ses_inside_at_atom_centre() {
    // The atom centre is unambiguously inside the molecular volume — no
    // probe can fit anywhere within `probe` of it.
    let atoms = vec![atom([0.0, 0.0, 0.0], 1.7, 0)];
    let probe = 1.4;
    let voxel = 0.25_f32;
    let r_vox = (probe / voxel).ceil() as u32;
    let g = connolly_ses_field([0.0, 0.0, 0.0], &atoms, probe, r_vox, voxel);
    assert!(g <= 0.0, "atom centre should be inside SES, g_ses = {g}");
}

#[test]
fn connolly_ses_outside_far_from_molecule() {
    let atoms = vec![atom([0.0, 0.0, 0.0], 1.7, 0)];
    let probe = 1.4;
    let voxel = 0.25_f32;
    let r_vox = (probe / voxel).ceil() as u32;
    // 10 Å away — well clear of the molecule + probe shell.
    let g = connolly_ses_field([10.0, 0.0, 0.0], &atoms, probe, r_vox, voxel);
    assert!(g > 0.0, "deep solvent should be outside SES, g_ses = {g}");
}

#[test]
fn connolly_ses_neck_present_when_atoms_overlap() {
    // Atoms close enough that the midpoint is deep inside both vdW shells:
    // the rolling probe cannot squeeze through ⇒ neck is part of SES.
    let r = 2.5_f32;
    let probe = 1.0_f32;
    let half = (r - probe) - 0.1;
    let atoms = vec![atom([-half, 0.0, 0.0], r, 0), atom([half, 0.0, 0.0], r, 1)];
    let voxel = 0.25_f32;
    let r_vox = (probe / voxel).ceil() as u32;
    let g_mid = connolly_ses_field([0.0, 0.0, 0.0], &atoms, probe, r_vox, voxel);
    assert!(
        g_mid <= 0.0,
        "midpoint should be inside SES neck, g_ses = {g_mid}"
    );
}

#[test]
fn owner_picks_nearest_atom() {
    let atoms = vec![
        atom([-3.0, 0.0, 0.0], 1.5, 7),
        atom([3.0, 0.0, 0.0], 1.5, 11),
    ];
    assert_eq!(owner_atom([-2.5, 0.0, 0.0], &atoms), Some(7));
    assert_eq!(owner_atom([2.5, 0.0, 0.0], &atoms), Some(11));
    assert_eq!(owner_atom([0.1, 0.0, 0.0], &atoms), Some(11));
}

#[test]
fn empty_grid_layout_returns_none() {
    assert!(build_sas_grid(&[], 1.4, 0.5).is_none());
    assert!(build_vdw_sdf_grid(&[], 1.4, 0.5).is_none());
}

#[test]
fn marching_cubes_empty_when_grid_below_iso() {
    // All-zero grid, iso = 0.5 ⇒ no triangles.
    let grid = Grid3D {
        bbox_min: [0.0; 3],
        voxel_size: 1.0,
        dims: [4, 4, 4],
        values: vec![0.0; 64],
    };
    let (verts, idx) = cpu_marching_cubes(&grid, 0.5);
    assert!(verts.is_empty());
    assert!(idx.is_empty());
}

#[test]
fn marching_cubes_empty_when_grid_above_iso() {
    // All-one grid, iso = 0.5 ⇒ all corners inside, no surface.
    let grid = Grid3D {
        bbox_min: [0.0; 3],
        voxel_size: 1.0,
        dims: [4, 4, 4],
        values: vec![1.0; 64],
    };
    let (verts, idx) = cpu_marching_cubes(&grid, 0.5);
    assert!(verts.is_empty());
    assert!(idx.is_empty());
}

#[test]
fn marching_cubes_single_atom_produces_closed_mesh() {
    // SAS surface around an isolated atom: should be a closed triangle
    // mesh enclosing the atom centre. Sanity: every vertex lies near
    // distance r_eff from the centre; triangle count is positive and
    // a multiple of 1 (trivially).
    let r = 1.5;
    let probe = 1.4;
    let r_eff = r + probe;
    let atoms = vec![atom([0.0, 0.0, 0.0], r, 0)];
    let grid = build_sas_grid(&atoms, probe, 0.30).unwrap();
    let (verts, idx) = cpu_marching_cubes(&grid, SAS_ISO);

    assert!(!verts.is_empty(), "expected non-empty mesh for single atom");
    assert_closed_mesh(&verts, grid.voxel_size * 1e-4);
    assert_eq!(idx.len() % 3, 0, "indices not a multiple of 3");
    assert_eq!(
        verts.len(),
        idx.len(),
        "oracle does not dedupe — counts must match"
    );

    // Every vertex sits on the SAS iso-shell, so |v| ≈ r_eff (±voxel).
    let tol = 0.30; // one voxel of MC linear-interp slack
    for v in &verts {
        let d = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        assert!(
            (d - r_eff).abs() < tol,
            "vertex {:?} at distance {d}, expected ~{r_eff}",
            v
        );
    }
}

#[test]
fn marching_cubes_winding_is_outward() {
    // For a single atom, every triangle's geometric normal should point
    // away from the centre (signed dot with centroid > 0).
    let r = 1.5;
    let probe = 1.4;
    let atoms = vec![atom([0.0, 0.0, 0.0], r, 0)];
    let grid = build_sas_grid(&atoms, probe, 0.30).unwrap();
    let (verts, idx) = cpu_marching_cubes(&grid, SAS_ISO);
    assert!(!idx.is_empty());

    let mut outward = 0usize;
    let mut total = 0usize;
    for tri in idx.as_chunks::<3>().0 {
        let a = verts[tri[0] as usize];
        let b = verts[tri[1] as usize];
        let c = verts[tri[2] as usize];
        let ab = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let ac = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let n = [
            ab[1] * ac[2] - ab[2] * ac[1],
            ab[2] * ac[0] - ab[0] * ac[2],
            ab[0] * ac[1] - ab[1] * ac[0],
        ];
        let centroid = [
            (a[0] + b[0] + c[0]) / 3.0,
            (a[1] + b[1] + c[1]) / 3.0,
            (a[2] + b[2] + c[2]) / 3.0,
        ];
        // Outward ⇔ normal aligned with centroid - centre (centre = 0).
        let dot = n[0] * centroid[0] + n[1] * centroid[1] + n[2] * centroid[2];
        if dot > 0.0 {
            outward += 1;
        }
        total += 1;
    }
    let frac = outward as f32 / total as f32;
    assert!(
        frac > 0.95,
        "only {outward}/{total} triangles point outward (frac = {frac:.3}) — winding broken"
    );
}
