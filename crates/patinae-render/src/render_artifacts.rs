//! Renderer-owned GPU artifact descriptions.
//!
//! These types describe scene buffers and command-scoped geometry views.
//! They intentionally do not contain ray-tracing concepts; plugin hosts can
//! turn buffer references into opaque ABI handles for any trusted GPU
//! plugin that wants to run compute work next to the renderer.
//!
//! A snapshot is a command-scoped view of renderer state after `RenderState`
//! has synchronized its scene store and representation buffers. The snapshot
//! borrows geometry in its rendered layout. Version 5 requires `StdVertices`
//! and `Indices` for both triangle and line lists. Callers must not retain it
//! across mutable renderer work, device recreation, or plugin commands.
//!
//! # Layout Version
//!
//! `RENDER_ARTIFACT_LAYOUT_VERSION` changes when a plugin-visible role,
//! stride, topology meaning, representation slot, or count-source rule changes.
//! Plugin code should reject unknown versions instead of guessing layouts.
//!
//! # Shared Buffer Layouts
//!
//! `SceneAtoms` uses the 16-byte `AtomGpu` layout: `vdw`, `repr_flags`,
//! `alpha_pack_a`, and `alpha_pack_b` at offsets 0, 4, 8, and 12. Version 3
//! removes the unused trailing 16 bytes from the version 2 atom record.
//!
//! `StdVertices` uses the 24-byte `StdVertex` layout shared by cartoon,
//! ribbon, surface, and mesh-wireframe output: `position` is three `f32` lanes
//! at byte offsets 0, 4, and 8; `normal_oct` is a packed octahedral normal at
//! byte offset 12; `group_id` is at byte offset 16; `flags` is at byte offset
//! 20. Consumers use `atom_offset + group_id` to address per-atom scene data.
//!
//! `SceneColorLut` uses `ColorLutEntry` with stride 64. The first 16 bytes are
//! base RGBA as four `f32` lanes. The next 48 bytes are twelve `u32` slots:
//! sphere, stick, line, dot, cartoon, ribbon, surface, mesh, ellipsoid, and
//! three padding slots. A slot value of `REP_COLOR_INHERIT` means the consumer
//! should use the base RGBA.
//!
//! # Representation Slots
//!
//! Representation color slots are stable in this order: sphere 0, stick 1,
//! line 2, dot 3, cartoon 4, ribbon 5, surface 6, mesh 7, ellipsoid 8.
//! `Other` is never assigned a color-LUT slot by this contract.
//!
//! # Count Sources
//!
//! Instance draws use `element_count` when neither an `InstanceCount` buffer
//! (one `u32`) nor an `IndirectDraw` buffer (four words) is present.
//! `max_element_count` bounds the number of instances.
//!
//! Mesh draws count indices, including repeated corners. An indirect count
//! comes from the first word of the five-word `IndexedIndirectDraw` record
//! and is bounded by `capacity`. Use the descriptor's `first_index` and signed
//! `base_vertex` exactly once, even when several draws share an index range.

use crate::picking::RepKind;

/// Layout version for renderer GPU artifacts exposed to plugins.
///
/// Bump this when a plugin-visible artifact role, stride, topology semantic,
/// representation color slot, or count-source rule changes.
pub const RENDER_ARTIFACT_LAYOUT_VERSION: u32 = 5;

/// Semantic role of a renderer-owned GPU buffer.
///
/// Roles describe the buffer layout expected by consumers. The buffer is still
/// owned by `RenderState` and must be surfaced to plugins only as a
/// command-scoped opaque handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderArtifactBufferRole {
    FrameUniforms,
    SceneAtoms,
    SceneCoords,
    SceneBonds,
    SceneColorLut,
    SceneMaskLut,
    SceneMarkerLut,
    SceneCsrOffsets,
    SceneCsrIndices,
    SceneObjectTable,
    SphereInstances,
    StickInstances,
    LineInstances,
    StdVertices,
    InstanceCount,
    IndirectDraw,
    /// Unsigned 32-bit corner indices.
    Indices,
    /// Five words of indexed draw arguments, starting with the index count.
    IndexedIndirectDraw,
}

#[doc(inline)]
pub use crate::representations::mesh::{CornerOwners, MeshTopology};

/// Analytic primitive types in instance buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenderArtifactInstanceTopology {
    Spheres,
    Cylinders,
    Lines,
}

/// Renderer GPU buffer plus neutral layout metadata.
///
/// `stride` is the byte distance between logical elements for this role.
/// `element_count` is the backing allocation count for role layouts that have
/// fixed-size elements; draw-time counts may still come from a representation's
/// count or indirect buffer.
#[derive(Debug, Clone)]
pub struct RenderArtifactBufferRef<'a> {
    pub role: RenderArtifactBufferRole,
    pub buffer: &'a wgpu::Buffer,
    pub size: u64,
    pub stride: u64,
    pub element_count: u64,
}

impl<'a> RenderArtifactBufferRef<'a> {
    pub(crate) fn new(
        role: RenderArtifactBufferRole,
        buffer: &'a wgpu::Buffer,
        stride: u64,
        element_count: u64,
    ) -> Self {
        Self {
            role,
            size: buffer.size(),
            buffer,
            stride,
            element_count,
        }
    }
}

/// Source of the index count. Only the count is dynamic for an indirect draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderArtifactIndexCount {
    Direct(u32),
    Indirect { buffer: usize, capacity: u32 },
}

/// An index range with a signed base and an absolute vertex window.
///
/// Each index plus the base must lie in the declared half-open vertex range.
/// Both offsets count elements in the original buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderArtifactIndexRange {
    pub index_buffer_index: usize,
    pub first_index: u32,
    pub index_count: RenderArtifactIndexCount,
    pub base_vertex: i32,
    pub first_vertex: u32,
    pub vertex_count: u32,
    pub topology: MeshTopology,
    pub owners: CornerOwners,
}

/// Geometry and count sources for one draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderArtifactDraw {
    Instances {
        topology: RenderArtifactInstanceTopology,
        count: Option<usize>,
        indirect: Option<usize>,
        element_count: u64,
        max_element_count: u64,
    },
    IndexedMesh(RenderArtifactIndexRange),
}

/// One displayed representation backed by renderer GPU artifacts.
///
/// The geometry buffer index points into the same snapshot's `buffers` vector.
/// `atom_offset` and `atom_count` identify the object's range inside shared
/// scene-store buffers such as `SceneColorLut`.
#[derive(Debug, Clone, Copy)]
pub struct RenderArtifactRep {
    pub object_id: u32,
    pub rep_kind: RepKind,
    pub geometry_buffer_index: usize,
    pub draw: RenderArtifactDraw,
    pub atom_offset: u32,
    pub atom_count: u32,
    pub material_rgba: [f32; 4],
    pub transparency: f32,
}

/// Command-scoped snapshot of renderer GPU artifacts.
///
/// `cull_pass_initialized` indicates whether count and indirect buffers have
/// meaningful culling results for the current renderer state. When it is
/// false, consumers that depend on GPU-side counts should reject the snapshot
/// or use only direct-count representations.
#[derive(Debug)]
pub struct RenderArtifactSnapshot<'a> {
    pub layout_version: u32,
    pub scene_bounds_min: [f32; 3],
    pub scene_bounds_max: [f32; 3],
    pub cull_pass_initialized: bool,
    pub buffers: Vec<RenderArtifactBufferRef<'a>>,
    pub reps: Vec<RenderArtifactRep>,
}
