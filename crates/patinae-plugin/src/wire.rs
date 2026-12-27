//! Versioned runtime wire payloads.
//!
//! Dynamic plugins exchange rich runtime data with the host as MessagePack
//! bytes. This module owns those DTOs so the FFI boundary stays limited to
//! pointer-length byte views and opaque handles.

use std::io::Read;

use patinae_cmd::{
    CommandAction, DynamicSettingRegistry, OutputMessage, ParsedCommand, TaskInvocation,
};
use patinae_framework::atom_stream::{AtomChunk, AtomStreamRequest};
use patinae_framework::message::AppMessage;
use patinae_framework::plugin_ui::{PanelAction, PanelEvent, PanelSnapshot};
use patinae_mol::ObjectMolecule;
use patinae_render::{
    DisplayedGeometry, DisplayedMaterial, DisplayedMesh, DisplayedMeshVertex,
    DisplayedObjectGeometry, DisplayedPrimitive, ObjectId, RepKind, TraceCylinder,
    TraceGeometryChunk, TraceLineSegment, TraceMaterial, TracePointSample, TraceSphere,
    TraceTriangle,
};
use patinae_scene::{
    Camera, GpuBatchResult, GpuBindGroupDescriptor, GpuBindGroupLayoutDescriptor,
    GpuBufferDescriptor, GpuCacheStats, GpuCachedHandle, GpuComputePipelineDescriptor, GpuHandle,
    GpuPipelineLayoutDescriptor, GpuRenderPipelineDescriptor, GpuSamplerDescriptor,
    GpuShaderModuleDescriptor, GpuSubmitBatch, GpuTextureDescriptor, GpuTextureViewDescriptor,
    LabelObjectView, MovieStateSnapshot, RenderArtifactSnapshotDescriptor, SceneView, Session,
    ViewportImage,
};
use patinae_settings::{
    DynamicSettingDescriptor, DynamicSettingValues, SettingType, SettingValue, SideEffectCategory,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};

pub use crate::ffi::RUNTIME_WIRE_VERSION;

/// Maximum MessagePack payload copied across the runtime ABI.
pub const MAX_WIRE_PAYLOAD_LEN: usize = 64 * 1024 * 1024;

/// Magic header for displayed-geometry spool files.
///
/// Spools are process-local handoff files used when geometry is too large for
/// one ABI payload. Keeping a versioned header makes stale or mismatched files
/// fail before any chunk decoding starts.
pub const DISPLAYED_GEOMETRY_SPOOL_MAGIC: &[u8; 8] = b"PTGEO01\0";

mod displayed_geometry;
mod trace_geometry;

pub use displayed_geometry::{
    displayed_geometry_chunk_from_wire, displayed_geometry_from_wire, displayed_geometry_to_wire,
    displayed_object_geometry_to_wire, displayed_primitive_to_wire,
};
pub use trace_geometry::{trace_geometry_chunk_from_wire, trace_geometry_chunk_to_wire};

/// Snapshot of dynamic registrations and legacy setting aliases.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDynamicSettings {
    /// Canonical dynamic descriptors and their stable owners.
    pub entries: Vec<WireDynamicSetting>,
    /// Registered deprecated names mapped to their canonical settings.
    pub legacy_aliases: std::collections::BTreeMap<String, String>,
}

impl WireDynamicSettings {
    /// Capture the registrations visible to a command, panel or poll handler.
    pub fn from_registry(registry: Option<&DynamicSettingRegistry>) -> Self {
        let registry = registry.unwrap_or(DynamicSettingRegistry::builtins());
        let entries = registry
            .names()
            .filter_map(|name| {
                let entry = registry.lookup(name)?;
                Some(WireDynamicSetting {
                    descriptor: (&entry.descriptor).into(),
                    owner: entry.owner.clone(),
                })
            })
            .collect();
        Self {
            entries,
            legacy_aliases: registry
                .legacy_aliases()
                .iter()
                .filter(|(_, name)| {
                    registry.lookup(name).is_some()
                        || patinae_settings::registry::lookup_by_name(name).is_some()
                })
                .map(|(old, name)| (old.clone(), name.clone()))
                .collect(),
        }
    }
}

/// Serialized dynamic setting state.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDynamicSetting {
    /// Setting descriptor metadata.
    pub descriptor: WireDynamicSettingDescriptor,
    /// Stable extension name used to resolve session values.
    pub owner: String,
}

/// Serialized dynamic setting descriptor.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDynamicSettingDescriptor {
    /// Setting name.
    pub name: String,
    /// Value type.
    pub setting_type: SettingType,
    /// Default value.
    pub default: SettingValue,
    /// Optional minimum value.
    pub min: Option<f32>,
    /// Optional maximum value.
    pub max: Option<f32>,
    /// Named value hints.
    pub value_hints: Vec<(String, SettingValue)>,
    /// Side effects for host invalidation.
    pub side_effects: Vec<SideEffectCategory>,
    /// Whether object-specific values are accepted.
    pub object_overridable: bool,
}

/// Lightweight identity for a viewport image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireViewportImageSummary {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Image byte length.
    pub len: usize,
    /// Host-computed identity for change detection.
    pub signature: u64,
}

/// Lightweight host state used by per-frame poll callbacks.
#[derive(Clone, Serialize, Deserialize)]
pub struct WirePollSharedInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Explicit values visible to registered extensions in this session.
    pub dynamic_values: DynamicSettingValues,
    /// Scene generation counter.
    pub scene_generation: u64,
    /// Loaded object names.
    pub object_names: Vec<String>,
    /// All named selections in lexicographic order, including hidden and empty selections.
    pub selection_names: Vec<String>,
    /// Unmodified recent atom paths in list order (`pk1`, `pk2`, and so on).
    ///
    /// Includes instance qualifiers. Removing a pick shifts subsequent indices.
    pub pick_paths: Vec<String>,
    /// Current camera state.
    pub camera: Camera,
    /// Current movie state.
    pub movie: MovieStateSnapshot,
    /// Current global settings, keyed by group and field name.
    #[serde(serialize_with = "patinae_settings::Settings::serialize_named")]
    pub settings: patinae_settings::Settings,
    /// Current background color.
    pub clear_color: [f32; 3],
    /// Viewport image identity without pixel bytes.
    pub viewport_image: Option<WireViewportImageSummary>,
    /// Known command names.
    pub command_names: Vec<String>,
    /// Known setting names.
    pub setting_names: Vec<String>,
    /// Host-owned dynamic setting state.
    pub dynamic_settings: WireDynamicSettings,
}

/// Renderer-neutral displayed geometry for runtime command input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDisplayedGeometry {
    /// Display objects in render order.
    pub objects: Vec<WireDisplayedObjectGeometry>,
}

/// One renderer-neutral displayed-geometry chunk.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDisplayedGeometryChunk {
    /// Display objects in render order for this chunk.
    pub objects: Vec<WireDisplayedObjectGeometry>,
}

/// Process-local chunk spool for oversized displayed geometry.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDisplayedGeometrySpool {
    /// Filesystem path to the length-prefixed chunk stream.
    pub path: String,
    /// Number of chunks written by the host.
    pub chunk_count: usize,
}

/// Compact trace geometry chunk for command-scoped streaming.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireTraceGeometryChunk {
    /// Analytic spheres.
    pub spheres: Vec<WireTraceSphere>,
    /// Analytic cylinders.
    pub cylinders: Vec<WireTraceCylinder>,
    /// Triangle-list mesh primitives.
    pub triangles: Vec<WireTraceTriangle>,
    /// Semantic line samples.
    pub line_segments: Vec<WireTraceLineSegment>,
    /// Semantic point samples.
    pub point_samples: Vec<WireTracePointSample>,
}

/// Compact trace material.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireTraceMaterial {
    /// Final resolved RGBA color.
    pub rgba: [f32; 4],
    /// PyMOL-style transparency.
    pub transparency: f32,
}

/// Compact trace sphere.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireTraceSphere {
    /// Sphere center.
    pub center: [f32; 3],
    /// Sphere radius.
    pub radius: f32,
    /// Resolved material.
    pub material: WireTraceMaterial,
}

/// Compact trace cylinder.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireTraceCylinder {
    /// Cylinder start.
    pub start: [f32; 3],
    /// Cylinder end.
    pub end: [f32; 3],
    /// Cylinder radius.
    pub radius: f32,
    /// Material at the start.
    pub material_start: WireTraceMaterial,
    /// Material at the end.
    pub material_end: WireTraceMaterial,
}

/// Compact trace triangle.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireTraceTriangle {
    /// Triangle vertex positions.
    pub positions: [[f32; 3]; 3],
    /// Triangle vertex normals.
    pub normals: [[f32; 3]; 3],
    /// Pre-reduced material.
    pub material: WireTraceMaterial,
}

/// Semantic line sample.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireTraceLineSegment {
    /// Line start.
    pub start: [f32; 3],
    /// Line end.
    pub end: [f32; 3],
    /// Screen-space width in pixels.
    pub width_px: f32,
    /// Material at the start.
    pub material_start: WireTraceMaterial,
    /// Material at the end.
    pub material_end: WireTraceMaterial,
}

/// Semantic point sample.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireTracePointSample {
    /// Point position.
    pub position: [f32; 3],
    /// Screen-space radius in pixels.
    pub radius_px: f32,
    /// Resolved material.
    pub material: WireTraceMaterial,
}

/// Displayed geometry for one renderer object.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDisplayedObjectGeometry {
    /// Host renderer object id.
    pub object_id: u32,
    /// Displayed primitives for this object.
    pub primitives: Vec<WireDisplayedPrimitive>,
}

/// A displayed primitive in wire form.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireDisplayedPrimitive {
    /// Non-indexed triangle-list mesh.
    Mesh {
        /// Raw [`RepKind`] tag.
        rep: u8,
        /// Mesh vertices.
        vertices: Vec<WireDisplayedMeshVertex>,
    },
    /// Analytic sphere.
    Sphere {
        /// Raw [`RepKind`] tag.
        rep: u8,
        /// Owning atom id.
        owner_atom_id: u32,
        /// Sphere center.
        center: [f32; 3],
        /// Sphere radius.
        radius: f32,
        /// Resolved material.
        material: WireDisplayedMaterial,
    },
    /// Analytic cylinder.
    Cylinder {
        /// Raw [`RepKind`] tag.
        rep: u8,
        /// Owning atom ids.
        owner_atom_ids: [u32; 2],
        /// Cylinder start.
        start: [f32; 3],
        /// Cylinder end.
        end: [f32; 3],
        /// Cylinder radius.
        radius: f32,
        /// Material at the start.
        material_start: WireDisplayedMaterial,
        /// Material at the end.
        material_end: WireDisplayedMaterial,
    },
    /// Semantic screen-space line.
    LineSegment {
        /// Raw [`RepKind`] tag.
        rep: u8,
        /// Owning atom ids.
        owner_atom_ids: [u32; 2],
        /// Line start.
        start: [f32; 3],
        /// Line end.
        end: [f32; 3],
        /// Line width in pixels.
        width_px: f32,
        /// Material at the start.
        material_start: WireDisplayedMaterial,
        /// Material at the end.
        material_end: WireDisplayedMaterial,
    },
    /// Semantic screen-space point.
    PointSample {
        /// Raw [`RepKind`] tag.
        rep: u8,
        /// Owning atom id.
        owner_atom_id: u32,
        /// Point position.
        position: [f32; 3],
        /// Point radius in pixels.
        radius_px: f32,
        /// Resolved material.
        material: WireDisplayedMaterial,
    },
}

/// Displayed mesh vertex in wire form.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDisplayedMeshVertex {
    /// World position.
    pub position: [f32; 3],
    /// World normal.
    pub normal: [f32; 3],
    /// Owning atom id.
    pub owner_atom_id: u32,
    /// Resolved material.
    pub material: WireDisplayedMaterial,
    /// Renderer flags.
    pub flags: u32,
}

/// Display material in wire form.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WireDisplayedMaterial {
    /// Host-resolved base color.
    pub base_rgba: [f32; 4],
    /// Representation color.
    pub rep_rgba: [f32; 4],
    /// Final display color.
    pub rgba: [f32; 4],
    /// PyMOL-style transparency.
    pub transparency: f32,
}

/// Portable atom property value.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WireAtomPropertyValue {
    /// String value.
    Str(String),
    /// 32-bit float value.
    F32(f32),
    /// 32-bit integer value.
    I32(i32),
    /// 8-bit integer value.
    I8(i8),
    /// Boolean value.
    Bool(bool),
}

/// Portable atom property change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireAtomPropertyChange {
    /// Object name.
    pub object: String,
    /// Zero-based atom index.
    pub atom_index: u32,
    /// Property changes.
    pub changes: Vec<(String, WireAtomPropertyValue)>,
}

/// Portable viewer-side actions emitted by dynamic plugin polling.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireViewerAction {
    /// Apply atom property changes.
    ApplyAtomPropertyChanges(Vec<WireAtomPropertyChange>),
    /// Store a viewport overlay image.
    SetViewportImage(ViewportImage),
    /// Clear the viewport overlay image.
    ClearViewportImage,
    /// Request a viewport redraw.
    RequestRedraw,
    /// Invalidate plugin panel snapshots.
    RequestPanelUpdate,
}

/// Host-side query requested by a dynamic plugin.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireHostQuery {
    /// Forget an observer's pending wait without cancelling its task.
    ForgetTaskWait {
        id: u64,
    },
    TaskConfig {
        id: u64,
    },
    /// Terminate only this plugin's disconnected connection executor.
    FailTaskOwner {
        id: u64,
        owner_tag: u64,
    },
    /// Admit work for the requesting plugin before delivering an invocation.
    StartTask {
        id: u64,
        request: patinae_cmd::PluginTaskRequest,
        parent_id: Option<patinae_cmd::tasks::TaskId>,
    },
    /// Report progress or completion for work assigned to this plugin.
    TaskEvent {
        id: u64,
        task_id: patinae_cmd::tasks::TaskId,
        event: patinae_cmd::tasks::TaskEvent,
    },
    /// Apply a task's portable mutation and acknowledge only after application.
    TaskAction {
        id: u64,
        task_id: patinae_cmd::tasks::TaskId,
        action: WireViewerAction,
    },
    /// Execute a command attributed to its parent task.
    TaskCommand {
        id: u64,
        task_id: patinae_cmd::tasks::TaskId,
        command: String,
        silent: bool,
    },
    /// Await a terminal snapshot without blocking the host pump.
    WaitTask {
        id: u64,
        task_id: patinae_cmd::tasks::TaskId,
        waiter: Option<patinae_cmd::tasks::TaskId>,
        timeout_ms: Option<u64>,
    },

    /// Read an atomic task snapshot.
    GetTask {
        id: u64,
        task_id: patinae_cmd::tasks::TaskId,
    },
    /// List bounded task summaries.
    ListTasks {
        id: u64,
        request: patinae_cmd::tasks::TaskListRequest,
    },
    /// Request cancellation after the host read phase ends.
    CancelTask {
        id: u64,
        task_id: patinae_cmd::tasks::TaskId,
    },
    /// Return loaded object names.
    ObjectNames {
        id: u64,
    },
    /// Return the current camera view.
    View {
        id: u64,
    },
    /// Count atoms matching a selection expression.
    CountAtoms {
        id: u64,
        selection: String,
    },
    /// Return full viewport image bytes.
    ViewportImage {
        id: u64,
    },
    /// Return one portable label-object inspection snapshot.
    LabelObject {
        /// Correlation id.
        id: u64,
        /// Registry-owned label object name.
        name: String,
    },
    /// Open a host-owned atom stream.
    OpenAtomStream {
        /// Correlation id.
        id: u64,
        /// Stream request.
        request: AtomStreamRequest,
    },
    /// Read rows from a host-owned atom stream.
    ReadAtomStream {
        /// Correlation id.
        id: u64,
        /// Host-owned stream id.
        stream_id: u64,
        /// Maximum rows to return.
        max_rows: usize,
    },
    /// Close a host-owned atom stream.
    CloseAtomStream {
        /// Correlation id.
        id: u64,
        /// Host-owned stream id.
        stream_id: u64,
    },
}

/// Host-side query result delivered on a later poll.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireHostQueryResult {
    /// Correlation id.
    pub id: u64,
    /// Query value or portable error.
    pub result: Result<WireHostQueryValue, String>,
}

/// Host-side query value.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireHostQueryValue {
    TaskConfig(patinae_cmd::tasks::TaskConfig),
    TaskStarted(Result<patinae_cmd::tasks::TaskId, patinae_cmd::tasks::TaskStartError>),
    TaskAcknowledged(Result<bool, patinae_cmd::tasks::TaskError>),
    TaskWait(Result<patinae_cmd::tasks::TaskSnapshot, patinae_cmd::tasks::TaskError>),
    TaskCommand(Result<patinae_cmd::CommandReply, patinae_cmd::tasks::TaskError>),

    /// Task snapshot or a structured lookup failure.
    TaskSnapshot(Result<patinae_cmd::tasks::TaskSnapshot, patinae_cmd::tasks::TaskLookupError>),
    /// Task summaries or a structured cursor failure.
    TaskList(Result<patinae_cmd::tasks::TaskListPage, patinae_cmd::tasks::TaskLookupError>),
    /// Cancellation acknowledgement or a structured lookup failure.
    TaskCancel(Result<patinae_cmd::tasks::TaskCancelReply, patinae_cmd::tasks::TaskLookupError>),
    /// Loaded object names.
    ObjectNames(Vec<String>),
    /// Current camera view.
    View(SceneView),
    /// Atom count.
    CountAtoms(usize),
    /// Full viewport image bytes.
    ViewportImage(Option<ViewportImage>),
    /// Portable label-object inspection snapshot.
    LabelObject(Option<LabelObjectView>),
    /// Open atom stream metadata.
    AtomStreamOpened(WireAtomStreamOpened),
    /// Atom stream rows.
    AtomStreamChunk(AtomChunk),
    /// Atom stream closed.
    AtomStreamClosed,
}

/// Open atom stream metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireAtomStreamOpened {
    /// Host-owned stream id.
    pub stream_id: u64,
    /// Total rows in the stream.
    pub total_count: usize,
}

impl From<&DynamicSettingDescriptor> for WireDynamicSettingDescriptor {
    fn from(value: &DynamicSettingDescriptor) -> Self {
        Self {
            name: value.name.clone(),
            setting_type: value.setting_type,
            default: value.default.clone(),
            min: value.min,
            max: value.max,
            value_hints: value.value_hints.clone(),
            side_effects: value.side_effects.clone(),
            object_overridable: value.object_overridable,
        }
    }
}

impl From<WireDynamicSettingDescriptor> for DynamicSettingDescriptor {
    fn from(value: WireDynamicSettingDescriptor) -> Self {
        Self {
            name: value.name,
            setting_type: value.setting_type,
            default: value.default,
            min: value.min,
            max: value.max,
            value_hints: value.value_hints,
            side_effects: value.side_effects,
            object_overridable: value.object_overridable,
        }
    }
}

/// Command execution input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireCommandInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// MessagePack-encoded [`Session`].
    pub session: Vec<u8>,
    /// Current viewport image snapshot.
    pub viewport_image: Option<ViewportImage>,
    /// Parsed command invocation.
    pub parsed: ParsedCommand,
    /// Whether user-visible output should be suppressed.
    pub quiet: bool,
    /// Current viewport width.
    pub viewport_width: u32,
    /// Current viewport height.
    pub viewport_height: u32,
    /// Host-owned dynamic setting state.
    pub dynamic_settings: WireDynamicSettings,
    /// Host-resolved displayed geometry, when requested by the command.
    pub displayed_geometry: Option<WireDisplayedGeometry>,
    /// Host-resolved displayed geometry in process-local chunks.
    pub displayed_geometry_spool: Option<WireDisplayedGeometrySpool>,
}

/// Command-scoped host runtime request.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireCommandRuntimeRequest {
    /// Open a compact trace geometry stream.
    OpenTraceGeometryStream {
        /// Correlation id.
        id: u64,
    },
    /// Read the next compact trace geometry chunk.
    ReadTraceGeometryStream {
        /// Correlation id.
        id: u64,
        /// Host-owned stream id.
        stream_id: u64,
    },
    /// Close a compact trace geometry stream.
    CloseTraceGeometryStream {
        /// Correlation id.
        id: u64,
        /// Host-owned stream id.
        stream_id: u64,
    },
    /// Open a renderer artifact snapshot.
    OpenRenderArtifactSnapshot {
        /// Correlation id.
        id: u64,
    },
    /// Close a renderer artifact snapshot.
    CloseRenderArtifactSnapshot {
        /// Correlation id.
        id: u64,
        /// Host-owned snapshot id.
        snapshot_id: u64,
    },
    /// Query command-scoped GPU device limits.
    GpuDeviceLimits {
        /// Correlation id.
        id: u64,
    },
    /// Create a host-owned GPU buffer.
    GpuCreateBuffer {
        /// Correlation id.
        id: u64,
        /// Portable buffer descriptor.
        descriptor: GpuBufferDescriptor,
        /// Optional initial bytes copied by the host.
        initial_data: Option<Vec<u8>>,
    },
    /// Create a host-owned GPU texture.
    GpuCreateTexture {
        /// Correlation id.
        id: u64,
        descriptor: GpuTextureDescriptor,
    },
    /// Create a host-owned GPU texture view.
    GpuCreateTextureView {
        /// Correlation id.
        id: u64,
        descriptor: GpuTextureViewDescriptor,
    },
    /// Create a host-owned GPU sampler.
    GpuCreateSampler {
        /// Correlation id.
        id: u64,
        descriptor: GpuSamplerDescriptor,
    },
    /// Write bytes to a host-owned GPU buffer.
    GpuWriteBuffer {
        /// Correlation id.
        id: u64,
        /// Destination buffer handle.
        buffer: GpuHandle,
        /// Destination byte offset.
        offset: u64,
        /// Bytes copied by the host.
        data: Vec<u8>,
    },
    /// Copy bytes between host-owned GPU buffers.
    GpuCopyBufferToBuffer {
        /// Correlation id.
        id: u64,
        source: GpuHandle,
        source_offset: u64,
        destination: GpuHandle,
        destination_offset: u64,
        size: u64,
    },
    /// Read bytes from a host-owned GPU buffer.
    GpuReadBuffer {
        /// Correlation id.
        id: u64,
        buffer: GpuHandle,
        offset: u64,
        size: u64,
    },
    /// Create a WGSL shader module.
    GpuCreateShaderModule {
        /// Correlation id.
        id: u64,
        descriptor: GpuShaderModuleDescriptor,
    },
    /// Create a bind-group layout.
    GpuCreateBindGroupLayout {
        /// Correlation id.
        id: u64,
        descriptor: GpuBindGroupLayoutDescriptor,
    },
    /// Create a pipeline layout.
    GpuCreatePipelineLayout {
        /// Correlation id.
        id: u64,
        descriptor: GpuPipelineLayoutDescriptor,
    },
    /// Create a compute pipeline.
    GpuCreateComputePipeline {
        /// Correlation id.
        id: u64,
        descriptor: GpuComputePipelineDescriptor,
    },
    /// Create a render pipeline.
    GpuCreateRenderPipeline {
        /// Correlation id.
        id: u64,
        descriptor: GpuRenderPipelineDescriptor,
    },
    /// Create or lease a cached WGSL shader module.
    GpuCreateCachedShaderModule {
        /// Correlation id.
        id: u64,
        descriptor: GpuShaderModuleDescriptor,
    },
    /// Create or lease a cached bind-group layout.
    GpuCreateCachedBindGroupLayout {
        /// Correlation id.
        id: u64,
        descriptor: GpuBindGroupLayoutDescriptor,
    },
    /// Create or lease a cached pipeline layout.
    GpuCreateCachedPipelineLayout {
        /// Correlation id.
        id: u64,
        descriptor: GpuPipelineLayoutDescriptor,
    },
    /// Create or lease a cached compute pipeline.
    GpuCreateCachedComputePipeline {
        /// Correlation id.
        id: u64,
        descriptor: GpuComputePipelineDescriptor,
    },
    /// Create or lease a cached render pipeline.
    GpuCreateCachedRenderPipeline {
        /// Correlation id.
        id: u64,
        descriptor: GpuRenderPipelineDescriptor,
    },
    /// Query persistent GPU cache counters.
    GpuCacheStats {
        /// Correlation id.
        id: u64,
    },
    /// Drop persistent GPU cache entries for the active plugin.
    GpuDropPluginCache {
        /// Correlation id.
        id: u64,
    },
    /// Create a bind group.
    GpuCreateBindGroup {
        /// Correlation id.
        id: u64,
        descriptor: GpuBindGroupDescriptor,
    },
    /// Dispatch a compute pipeline.
    GpuDispatchCompute {
        /// Correlation id.
        id: u64,
        pipeline: GpuHandle,
        bind_groups: Vec<GpuHandle>,
        workgroups: [u32; 3],
    },
    /// Submit one ordered GPU command batch.
    GpuSubmitBatch {
        /// Correlation id.
        id: u64,
        batch: GpuSubmitBatch,
    },
    /// Promote a command-scoped GPU RGBA8 buffer to the native viewport.
    SetViewportGpuImageFromBuffer {
        /// Correlation id.
        id: u64,
        /// Source buffer handle.
        buffer: GpuHandle,
        /// Image width in pixels.
        width: u32,
        /// Image height in pixels.
        height: u32,
    },
    /// Drop host-owned GPU handles before command end.
    GpuDropHandles {
        /// Correlation id.
        id: u64,
        handles: Vec<GpuHandle>,
    },
}

/// Command-scoped host runtime response.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireCommandRuntimeResponse {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Correlation id.
    pub id: u64,
    /// Response value or portable error.
    pub result: Result<WireCommandRuntimeValue, String>,
}

/// Command-scoped host runtime response value.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireCommandRuntimeValue {
    /// Trace geometry stream was opened.
    TraceGeometryOpened(WireTraceGeometryOpened),
    /// Next trace geometry chunk, or `None` at end of stream.
    TraceGeometryChunk(Option<WireTraceGeometryChunk>),
    /// Pre-encoded trace geometry chunk bytes, or `None` at end of stream.
    TraceGeometryChunkBytes(Option<Vec<u8>>),
    /// Trace geometry stream was closed.
    TraceGeometryClosed,
    /// Render artifact snapshot was opened.
    RenderArtifactSnapshotOpened(RenderArtifactSnapshotDescriptor),
    /// Render artifact snapshot was closed.
    RenderArtifactSnapshotClosed,
    /// GPU device limits.
    GpuDeviceLimits(patinae_scene::GpuDeviceLimits),
    /// Newly-created GPU resource handle.
    GpuHandle(GpuHandle),
    /// Command-scoped lease of a cached GPU resource.
    GpuCachedHandle(GpuCachedHandle),
    /// Persistent GPU cache counters.
    GpuCacheStats(GpuCacheStats),
    /// GPU operation completed without a value.
    GpuOk,
    /// Bytes read from a GPU buffer.
    GpuBytes(Vec<u8>),
    /// Result of an ordered GPU command batch.
    GpuBatchResult(GpuBatchResult),
}

/// Open trace geometry stream metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireTraceGeometryOpened {
    /// Host-owned stream id.
    pub stream_id: u64,
}

/// Command execution output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireCommandOutput {
    /// Original to current names for objects with settings that survived the command.
    pub setting_objects: std::collections::BTreeMap<String, String>,
    /// Work descriptions admitted by the receiving host.
    pub task_requests: Vec<patinae_cmd::AsyncCommandRequest>,
    /// Command work was queued rather than completed.
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Command result, using a string error for portability.
    pub result: Result<(), String>,
    /// Messages printed by the command.
    pub output: Vec<OutputMessage>,
    /// Host actions requested by the command.
    pub actions: Vec<CommandAction>,
    /// MessagePack-encoded replacement [`Session`], or empty bytes for no replacement.
    ///
    /// Applied only for successful commands requesting a full session. Encoding an
    /// empty `Session` still requests replacement; an empty byte vector does not.
    pub session: Vec<u8>,
    /// Whether the command explicitly replaced the whole session.
    pub session_replaced: bool,
    /// Viewport image set by the plugin, if any.
    pub viewport_image: Option<ViewportImage>,
    /// Whether `viewport_image` should be applied to the host CPU viewport slot.
    pub viewport_image_changed: bool,
}

/// Shared host state input for panel and poll callbacks.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireSharedInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// MessagePack-encoded [`Session`].
    pub session: Vec<u8>,
    /// Scene generation counter.
    pub scene_generation: u64,
    /// Viewport image snapshot.
    pub viewport_image: Option<ViewportImage>,
    /// Known command names.
    pub command_names: Vec<String>,
    /// Known setting names.
    pub setting_names: Vec<String>,
    /// Host-owned dynamic setting state.
    pub dynamic_settings: WireDynamicSettings,
}

/// Panel event input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WirePanelEventInput {
    /// Shared host state snapshot.
    pub shared: WireSharedInput,
    /// Frontend event.
    pub event: PanelEvent,
}

/// Panel event output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WirePanelEventOutput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Panel actions emitted by the plugin.
    pub actions: Vec<PanelAction>,
}

/// Panel snapshot output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WirePanelSnapshotOutput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Snapshot to render.
    pub snapshot: PanelSnapshot,
}

/// Canonical receipt with a plugin-local routing token.
pub type WireCommandResult = crate::registrar::CommandResult;

/// Deferred command execution request.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireCommandExecRequest {
    /// Correlation ID.
    pub id: u64,
    /// Command text.
    pub command: String,
    /// Whether execution should suppress echo/output.
    pub silent: bool,
}

/// Dynamic command registration request.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireDynCmdRegistration {
    /// Command name.
    pub name: String,
    /// Short description.
    pub description: String,
    /// Usage text.
    pub usage: String,
    /// Argument help text.
    pub arguments: String,
    pub owner_tag: Option<u64>,
}

/// Portable hotkey action.
#[derive(Clone, Serialize, Deserialize)]
pub enum WireHotkeyAction {
    /// Execute a command string.
    Command(String),
    /// Invoke a dynamic command.
    DynamicCommand { name: String, args: Vec<String> },
    /// Publish a custom message.
    Custom { topic: String, payload: Vec<u8> },
}

/// Portable hotkey registration.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireHotkeyRegistration {
    /// Key string to parse on the host side.
    pub key: String,
    /// Host-owned action.
    pub action: WireHotkeyAction,
}

/// Message handler poll input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WirePollInput {
    /// Cancellation signals addressed to this executor.
    pub task_cancellations: Vec<patinae_cmd::tasks::TaskId>,
    /// Lightweight shared host state.
    pub shared: WirePollSharedInput,
    /// Results from previously queued commands.
    pub command_results: Vec<WireCommandResult>,
    /// Results from previously queued host queries.
    pub host_query_results: Vec<WireHostQueryResult>,
    /// Dynamic command invocations since the last poll.
    pub task_invocations: Vec<TaskInvocation>,
    /// Plugin directories as UTF-8 paths.
    pub plugin_dirs: Vec<String>,
}

/// Message handler poll output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WirePollOutput {
    pub executor_failure: Option<String>,
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Bus messages emitted by the plugin.
    pub messages: Vec<AppMessage>,
    /// Deferred command executions.
    pub command_exec: Vec<WireCommandExecRequest>,
    /// Dynamic command registrations.
    pub dynamic_registrations: Vec<WireDynCmdRegistration>,
    /// Dynamic command unregistrations.
    pub dynamic_unregistrations: Vec<String>,
    /// Hotkey registrations.
    pub hotkey_registrations: Vec<WireHotkeyRegistration>,
    /// Hotkey unregistrations.
    pub hotkey_unregistrations: Vec<String>,
    /// Portable host queries requested by the plugin.
    pub host_queries: Vec<WireHostQuery>,
    /// Portable viewer actions requested by the plugin.
    pub viewer_actions: Vec<WireViewerAction>,
}

/// Message delivery input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireMessageInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Broadcast message.
    pub message: AppMessage,
}

/// Message delivery output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireMessageOutput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Bus messages emitted by the plugin.
    pub messages: Vec<AppMessage>,
}

/// Script handler input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireScriptInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Script path.
    pub path: String,
}

/// Script handler output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireScriptOutput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Script dispatch result.
    pub result: Result<patinae_cmd::AsyncCommandRequest, String>,
}

/// File format reader input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireFormatReadInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// File extension without a dot.
    pub extension: String,
    /// Full file bytes read by the host.
    pub bytes: Vec<u8>,
}

/// File format reader output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireFormatReadOutput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// Parsed molecules or a portable error.
    pub result: Result<Vec<ObjectMolecule>, String>,
}

/// File format writer input.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireFormatWriteInput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// File extension without a dot.
    pub extension: String,
    /// Molecules selected by the host.
    pub molecules: Vec<ObjectMolecule>,
}

/// File format writer output.
#[derive(Clone, Serialize, Deserialize)]
pub struct WireFormatWriteOutput {
    /// Must equal [`RUNTIME_WIRE_VERSION`].
    pub wire_version: u32,
    /// File bytes to write or a portable error.
    pub result: Result<Vec<u8>, String>,
}

/// Reads displayed-geometry chunks from a process-local spool.
///
/// # Errors
///
/// Returns a string when the file is missing, malformed, exceeds the ABI
/// payload limit for any chunk, or the visitor rejects a decoded chunk.
pub fn for_each_displayed_geometry_spool_chunk(
    spool: &WireDisplayedGeometrySpool,
    mut visitor: impl FnMut(DisplayedGeometry) -> Result<(), String>,
) -> Result<(), String> {
    let mut file = std::fs::File::open(&spool.path)
        .map_err(|error| format!("open displayed geometry spool: {error}"))?;
    let mut magic = [0u8; DISPLAYED_GEOMETRY_SPOOL_MAGIC.len()];
    file.read_exact(&mut magic)
        .map_err(|error| format!("read displayed geometry spool header: {error}"))?;
    if &magic != DISPLAYED_GEOMETRY_SPOOL_MAGIC {
        return Err("displayed geometry spool header did not match".to_string());
    }

    for _ in 0..spool.chunk_count {
        let mut len_bytes = [0u8; 8];
        file.read_exact(&mut len_bytes)
            .map_err(|error| format!("read displayed geometry chunk length: {error}"))?;
        let len = u64::from_le_bytes(len_bytes) as usize;
        if len > MAX_WIRE_PAYLOAD_LEN {
            return Err("displayed geometry chunk exceeds ABI limit".to_string());
        }
        let mut bytes = vec![0u8; len];
        file.read_exact(&mut bytes)
            .map_err(|error| format!("read displayed geometry chunk: {error}"))?;
        let chunk: WireDisplayedGeometryChunk = decode(&bytes)?;
        visitor(displayed_geometry_chunk_from_wire(chunk))?;
    }

    Ok(())
}

/// Serialize a wire value to MessagePack bytes.
///
/// # Errors
///
/// Returns a string if MessagePack serialization fails.
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, String> {
    rmp_serde::to_vec(value).map_err(|error| error.to_string())
}

/// Deserialize a wire value from MessagePack bytes.
///
/// # Errors
///
/// Returns a string when the payload is too large or malformed.
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, String> {
    if bytes.len() > MAX_WIRE_PAYLOAD_LEN {
        return Err("wire payload exceeds ABI limit".to_string());
    }
    rmp_serde::from_slice(bytes).map_err(|error| error.to_string())
}

/// Encode a session to MessagePack bytes.
///
/// # Errors
///
/// Returns a string if session serialization fails.
pub fn encode_session(session: &Session) -> Result<Vec<u8>, String> {
    rmp_serde::to_vec_named(session).map_err(|error| error.to_string())
}

/// Decode a session from MessagePack bytes.
///
/// # Errors
///
/// Returns a string if the payload is too large or malformed.
pub fn decode_session(bytes: &[u8]) -> Result<Session, String> {
    if bytes.len() > MAX_WIRE_PAYLOAD_LEN {
        return Err("wire payload exceeds ABI limit".into());
    }
    patinae_session::prs::decode_session_snapshot(bytes).map_err(|error| error.to_string())
}

/// Decode a command's session edit, retaining settings absent from its schema.
///
/// # Errors
/// Returns an error if the payload exceeds the wire limit or is malformed.
pub fn decode_session_edit(
    bytes: &[u8],
    current: &Session,
    surviving_objects: &std::collections::BTreeMap<String, String>,
) -> Result<Session, String> {
    if bytes.len() > MAX_WIRE_PAYLOAD_LEN {
        return Err("wire payload exceeds ABI limit".into());
    }
    patinae_session::prs::decode_session_edit(bytes, current, surviving_objects)
        .map_err(|error| error.to_string())
}

/// Build a dynamic setting registry from wire entries.
///
/// The peer may use another settings revision. A legacy alias is skipped when
/// its target is unknown here, or when its old name is still a built-in
/// setting here. Other registration conflicts remain errors.
///
/// # Errors
///
/// Returns a string if a descriptor collides with an existing setting, or a
/// legacy alias for a known target conflicts with another registration.
pub fn dynamic_registry_from_wire(
    snapshot: &WireDynamicSettings,
) -> Result<DynamicSettingRegistry, String> {
    let mut registry = DynamicSettingRegistry::empty();
    for entry in &snapshot.entries {
        let descriptor: DynamicSettingDescriptor = entry.descriptor.clone().into();
        registry.register(&entry.owner, descriptor)?;
    }
    let builtin = |name: &str| patinae_settings::registry::lookup_by_name(name).is_some();
    for (legacy, canonical) in &snapshot.legacy_aliases {
        let target_known = builtin(canonical) || registry.lookup(canonical).is_some();
        if !target_known || builtin(legacy) {
            continue;
        }
        registry.register_legacy_alias(legacy, canonical)?;
    }
    Ok(registry)
}

#[test]
fn imported_aliases_skip_builtins_from_another_settings_revision() {
    let aliases = |pairs: &[(&str, &str)]| WireDynamicSettings {
        entries: Vec::new(),
        legacy_aliases: pairs
            .iter()
            .map(|(legacy, canonical)| ((*legacy).to_owned(), (*canonical).to_owned()))
            .collect(),
    };
    let restored = dynamic_registry_from_wire(&aliases(&[
        ("old_ambient", "ambient"),
        ("retired_name", "setting_added_by_a_newer_host"),
        ("orthoscopic", "setting_that_replaced_a_builtin"),
        ("ambient", "mouse_wheel_scale"),
    ]))
    .unwrap();
    assert_eq!(restored.legacy_aliases().len(), 1);
    assert_eq!(restored.legacy_aliases()["old_ambient"], "ambient");

    assert!(dynamic_registry_from_wire(&aliases(&[("", "ambient")])).is_err());
    assert!(
        dynamic_registry_from_wire(&aliases(&[("first", "ambient"), ("second", "ambient")]))
            .is_err()
    );
}

#[test]
fn poll_settings_are_named_inside_the_positional_message() {
    let mut settings = patinae_settings::Settings::default();
    settings.ui.theme = patinae_settings::ThemeMode::Light;
    settings.ui.performance_hud = true;
    settings.behavior.max_recent_picks = 3;
    let input = WirePollSharedInput {
        wire_version: RUNTIME_WIRE_VERSION,
        dynamic_values: DynamicSettingValues::default(),
        scene_generation: 7,
        object_names: vec!["obj".into()],
        selection_names: Vec::new(),
        pick_paths: Vec::new(),
        camera: Camera::default(),
        movie: MovieStateSnapshot {
            frame_count: 1,
            current_frame: 0,
            is_playing: false,
            rock_enabled: false,
        },
        settings,
        clear_color: [0.25, 0.5, 0.75],
        viewport_image: None,
        command_names: vec!["get".into()],
        setting_names: vec!["theme".into()],
        dynamic_settings: WireDynamicSettings::from_registry(None),
    };
    let bytes = encode(&input).unwrap();
    // The full map must match the ordinary named snapshot, including nested groups.
    let named = rmp_serde::to_vec_named(&input.settings).unwrap();
    assert!(bytes.windows(named.len()).any(|window| window == named));
    let decoded: WirePollSharedInput = decode(&bytes).unwrap();
    assert_eq!(decoded.clear_color, input.clear_color);
    assert!(decoded.settings.ui.performance_hud);
    assert_eq!(decoded.settings.behavior.max_recent_picks, 3);

    #[derive(Deserialize)]
    struct OlderUi {
        theme: String,
    }
    #[derive(Deserialize)]
    struct OlderPeer {
        ui: OlderUi,
    }
    assert_eq!(decode::<OlderPeer>(&named).unwrap().ui.theme, "Light");

    // Another SDK has an extra setting before theme and lacks performance_hud.
    #[derive(Serialize)]
    struct OtherUi {
        extra: bool,
        theme: &'static str,
    }
    let peer = std::collections::BTreeMap::from([(
        "ui",
        OtherUi {
            extra: true,
            theme: "Dark",
        },
    )]);
    let other = rmp_serde::to_vec_named(&peer).unwrap();
    let settings = decode::<patinae_settings::Settings>(&other).unwrap();
    assert_eq!(settings.ui.theme, patinae_settings::ThemeMode::Dark);
    assert!(!settings.ui.performance_hud);
    assert_eq!(settings.ui.mouse_wheel_scale, 0.5);
}

#[test]
fn runtime_settings_snapshot_preserves_the_active_legacy_aliases() {
    let mut source = DynamicSettingRegistry::new();
    assert!(source.unregister_legacy_alias("transparency"));
    source
        .register_legacy_alias("old_ambient", "ambient")
        .unwrap();
    let bytes = encode(&WireDynamicSettings::from_registry(Some(&source))).unwrap();
    let restored = dynamic_registry_from_wire(&decode(&bytes).unwrap()).unwrap();
    assert_eq!(restored.legacy_aliases(), source.legacy_aliases());
}

#[cfg(test)]
mod tests {
    #[test]
    fn task_outcomes_round_trip_nested_json_through_messagepack() {
        use patinae_cmd::tasks::{
            TaskData, TaskEffects, TaskId, TaskOutcome, TaskSnapshot, TaskState,
        };
        let mut data = TaskData {
            kind: "fetch".into(),
            schema_version: 1,
            payload: Default::default(),
        };
        data.payload["object"] = "fetched".into();
        data.payload["counts"]["atoms"] = 42.into();
        data.payload["coordinates"] = vec![1.5, 2.5, 3.5].into();
        for outcome in [
            TaskOutcome::success(Some(data), TaskEffects::Applied),
            TaskOutcome::failure("parse_failed", "invalid structure"),
            TaskOutcome::cancelled("user requested cancellation"),
        ] {
            let snapshot = TaskSnapshot {
                id: TaskId::new(123, 456),
                parent_id: None,
                effects: outcome.effects,
                diagnostics: Vec::new(),
                diagnostics_truncated: false,
                kind: "fetch".into(),
                origin: "host".into(),
                state: outcome.state(),
                revision: 4,
                progress: None,
                cancel_requested: outcome.state() == TaskState::Cancelled,
                cancellable: false,
                created_at_ms: 1,
                updated_at_ms: 2,
                outcome: Some(outcome),
            };
            let reply = super::WireHostQueryResult {
                id: 7,
                result: Ok(super::WireHostQueryValue::TaskSnapshot(
                    Ok(snapshot.clone()),
                )),
            };
            let decoded: super::WireHostQueryResult =
                super::decode(&super::encode(&reply).unwrap()).unwrap();
            let Ok(super::WireHostQueryValue::TaskSnapshot(Ok(decoded))) = decoded.result else {
                panic!("task snapshot variant must survive the wire");
            };
            assert_eq!(decoded, snapshot);
        }
    }

    use super::*;
    use patinae_scene::{
        CornerOwners, GpuBatchCommand, GpuBindingType, GpuCacheStats, GpuCacheStatus,
        GpuCachedHandle, GpuColor, GpuColorLoadOp, GpuColorOperations, GpuColorTargetState,
        GpuColorWriteMask, GpuCompareFunction, GpuDepthLoadOp, GpuDepthOperations,
        GpuDepthStencilState, GpuDeviceLimits, GpuExtent3d, GpuFace, GpuFragmentState,
        GpuFrontFace, GpuHandleKind, GpuMultisampleState, GpuOrigin3d, GpuPrimitiveState,
        GpuPrimitiveTopology, GpuRenderPassCommand, GpuRenderPassDescriptor,
        GpuRenderPipelineDescriptor, GpuStorageTextureAccess, GpuStoreOp, GpuTexelCopyBufferLayout,
        GpuTexelCopyTextureInfo, GpuTextureAspect, GpuTextureFormat, GpuTextureSampleType,
        GpuTextureViewDimension, GpuVertexAttribute, GpuVertexBufferLayout, GpuVertexFormat,
        GpuVertexState, GpuVertexStepMode, MeshTopology, RenderArtifactBufferDescriptor,
        RenderArtifactBufferRole, RenderArtifactDraw, RenderArtifactIndexCount,
        RenderArtifactIndexRange, RenderArtifactRepDescriptor, RenderArtifactRepKind,
    };
    use patinae_settings::groups::RecentPickLimit;
    use std::collections::BTreeMap;

    #[test]
    fn session_codec_is_named_and_preserves_recent_state() {
        let mut session = Session::new();
        let mut molecule = patinae_mol::ObjectMolecule::new("obj");
        for name in ["CA", "CB"] {
            molecule.add_atom(
                patinae_mol::AtomBuilder::new()
                    .name(name)
                    .element_symbol("C")
                    .resn("GLY")
                    .resv(1)
                    .chain("A")
                    .build(),
            );
        }
        session
            .registry
            .add(patinae_scene::MoleculeObject::with_name(molecule, "obj"));
        session.settings.behavior.max_recent_picks = 3;
        let paths = [0, 1].map(|atom_index| {
            patinae_scene::canonical_atom_path_for_hit(
                &patinae_scene::PickHit {
                    instance: None,
                    object_name: "obj".to_string(),
                    object_type: patinae_scene::ObjectType::Molecule,
                    atom_index: Some(patinae_select::AtomIndex(atom_index)),
                    position: Default::default(),
                    distance: 0.0,
                },
                session.registry.get_molecule("obj").unwrap().molecule(),
            )
            .unwrap()
        });
        for path in &paths {
            session
                .recent_atoms
                .insert(path.clone(), RecentPickLimit::Bounded(3));
        }

        let bytes = encode_session(&session).unwrap();
        let generic_bytes = encode(&session).unwrap();
        let shape: BTreeMap<String, serde::de::IgnoredAny> = rmp_serde::from_slice(&bytes).unwrap();
        let decoded = decode_session(&bytes).unwrap();

        assert!(shape.contains_key("recent_atoms"));
        assert!(
            rmp_serde::from_slice::<BTreeMap<String, serde::de::IgnoredAny>>(&generic_bytes)
                .is_err()
        );
        assert_eq!(decoded.settings.behavior.max_recent_picks, 3);
        assert_eq!(
            decoded.recent_atoms.paths().collect::<Vec<_>>(),
            paths.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert_eq!(RUNTIME_WIRE_VERSION, 26);
    }

    #[test]
    fn session_decoder_accepts_legacy_positional_shape() {
        let session = Session::new();
        let registry = session.registry.to_snapshot();
        let legacy = (
            registry,
            &session.camera,
            &session.selections,
            &session.scenes,
            &session.views,
            &session.movie,
            &session.settings,
            &session.named_palette,
            &session.palette,
            session.clear_color,
            session.clear_color_set,
        );
        let bytes = rmp_serde::to_vec_named(&legacy).unwrap();

        let decoded = decode_session(&bytes).unwrap();

        assert!(decoded.recent_atoms.is_empty());
        assert_eq!(decoded.settings.behavior.max_recent_picks, -1);
    }

    #[test]
    fn legacy_named_decoder_ignores_new_session_fields() {
        #[derive(Deserialize)]
        struct LegacySessionView {
            clear_color_set: bool,
        }

        let mut session = Session::new();
        session.clear_color_set = true;
        session
            .recent_atoms
            .insert("/new", RecentPickLimit::Unlimited);
        let bytes = encode_session(&session).unwrap();

        let decoded: LegacySessionView = rmp_serde::from_slice(&bytes).unwrap();

        assert!(decoded.clear_color_set);
    }

    #[test]
    fn render_artifact_snapshot_value_roundtrips() {
        let handle = GpuHandle {
            id: 7,
            kind: GpuHandleKind::Buffer,
            generation: 1,
        };
        let indices = GpuHandle {
            id: handle.id + 1,
            ..handle
        };
        let draw = RenderArtifactDraw::IndexedMesh(RenderArtifactIndexRange {
            topology: MeshTopology::Triangles,
            indices,
            first_index: 3,
            index_count: RenderArtifactIndexCount::Direct(6),
            base_vertex: -2,
            first_vertex: 0,
            vertex_count: 10,
            owners: CornerOwners::PerCorner,
        });
        let snapshot = RenderArtifactSnapshotDescriptor {
            snapshot_id: 11,
            layout_version: 5,
            scene_generation: 42,
            scene_bounds_min: [-1.0, -2.0, -3.0],
            scene_bounds_max: [1.0, 2.0, 3.0],
            cull_pass_initialized: true,
            device_limits: GpuDeviceLimits {
                min_storage_buffer_offset_alignment: 256,
                max_buffer_size: 1024,
                max_storage_buffer_binding_size: 512,
                max_compute_workgroups_per_dimension: 65_535,
                max_compute_invocations_per_workgroup: 256,
                max_compute_workgroup_size_x: 256,
                max_compute_workgroup_size_y: 256,
                max_compute_workgroup_size_z: 64,
                buffer_binding_array: true,
                storage_resource_binding_array: true,
            },
            buffers: vec![
                RenderArtifactBufferDescriptor {
                    handle,
                    role: RenderArtifactBufferRole::StdVertices,
                    size: 240,
                    stride: 24,
                    element_count: 10,
                },
                RenderArtifactBufferDescriptor {
                    handle: indices,
                    role: RenderArtifactBufferRole::Indices,
                    size: 36,
                    stride: 4,
                    element_count: 9,
                },
            ],
            reps: vec![RenderArtifactRepDescriptor {
                object_id: 3,
                rep_kind: RenderArtifactRepKind::Cartoon,
                geometry: handle,
                draw,
                atom_offset: 20,
                atom_count: 5,
                material_rgba: [0.1, 0.2, 0.3, 1.0],
                transparency: 0.25,
            }],
        };

        let value = WireCommandRuntimeValue::RenderArtifactSnapshotOpened(snapshot);
        let decoded: WireCommandRuntimeValue = decode(&encode(&value).unwrap()).unwrap();

        match decoded {
            WireCommandRuntimeValue::RenderArtifactSnapshotOpened(snapshot) => {
                assert_eq!(snapshot.snapshot_id, 11);
                assert_eq!(snapshot.reps[0].draw, draw);
                assert_eq!(snapshot.buffers[0].handle, handle);
                assert_eq!(snapshot.reps[0].rep_kind, RenderArtifactRepKind::Cartoon);
                assert_eq!(snapshot.scene_bounds_min, [-1.0, -2.0, -3.0]);
                assert_eq!(snapshot.reps[0].atom_offset, 20);
                assert_eq!(snapshot.reps[0].transparency, 0.25);
            }
            _ => panic!("unexpected runtime value"),
        }
    }

    #[test]
    fn gpu_cached_values_roundtrip() {
        let handle = GpuHandle {
            id: 99,
            kind: GpuHandleKind::ComputePipeline,
            generation: 7,
        };
        let cached = WireCommandRuntimeValue::GpuCachedHandle(GpuCachedHandle {
            handle,
            status: GpuCacheStatus::Hit,
        });
        let decoded: WireCommandRuntimeValue = decode(&encode(&cached).unwrap()).unwrap();

        match decoded {
            WireCommandRuntimeValue::GpuCachedHandle(cached) => {
                assert_eq!(cached.handle, handle);
                assert_eq!(cached.status, GpuCacheStatus::Hit);
            }
            _ => panic!("unexpected cached handle value"),
        }

        let stats = WireCommandRuntimeValue::GpuCacheStats(GpuCacheStats {
            hits: 3,
            misses: 2,
            entries: 4,
        });
        let decoded: WireCommandRuntimeValue = decode(&encode(&stats).unwrap()).unwrap();

        match decoded {
            WireCommandRuntimeValue::GpuCacheStats(stats) => {
                assert_eq!(stats.hits, 3);
                assert_eq!(stats.misses, 2);
                assert_eq!(stats.entries, 4);
            }
            _ => panic!("unexpected cache stats value"),
        }
    }

    #[test]
    fn gpu_texture_batch_and_binding_roundtrip() {
        let texture = GpuHandle {
            id: 3,
            kind: GpuHandleKind::Texture,
            generation: 1,
        };
        let buffer = GpuHandle {
            id: 4,
            kind: GpuHandleKind::Buffer,
            generation: 1,
        };
        let command = GpuBatchCommand::CopyTextureToBuffer {
            source: GpuTexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: GpuOrigin3d { x: 0, y: 0, z: 0 },
                aspect: GpuTextureAspect::All,
            },
            destination: buffer,
            destination_layout: GpuTexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(256),
                rows_per_image: Some(4),
            },
            size: GpuExtent3d {
                width: 4,
                height: 4,
                depth_or_array_layers: 1,
            },
        };
        let decoded: GpuBatchCommand = decode(&encode(&command).unwrap()).unwrap();
        assert_eq!(decoded, command);

        let command = GpuBatchCommand::DispatchComputeIndirect {
            pipeline: GpuHandle {
                id: 8,
                kind: GpuHandleKind::ComputePipeline,
                generation: 1,
            },
            bind_groups: vec![GpuHandle {
                id: 9,
                kind: GpuHandleKind::BindGroup,
                generation: 1,
            }],
            indirect_buffer: buffer,
            indirect_offset: 12,
        };
        let decoded: GpuBatchCommand = decode(&encode(&command).unwrap()).unwrap();
        assert_eq!(decoded, command);

        let command = GpuBatchCommand::SetProfileScope {
            name: "surface_compact".to_string(),
        };
        let decoded: GpuBatchCommand = decode(&encode(&command).unwrap()).unwrap();
        assert_eq!(decoded, command);

        let binding = GpuBindingType::StorageTexture {
            access: GpuStorageTextureAccess::WriteOnly,
            format: GpuTextureFormat::Rgba8Unorm,
            view_dimension: GpuTextureViewDimension::D2,
        };
        let decoded: GpuBindingType = decode(&encode(&binding).unwrap()).unwrap();
        assert_eq!(decoded, binding);

        let sampled = GpuBindingType::Texture {
            sample_type: GpuTextureSampleType::Float { filterable: true },
            view_dimension: GpuTextureViewDimension::D2,
            multisampled: false,
        };
        let decoded: GpuBindingType = decode(&encode(&sampled).unwrap()).unwrap();
        assert_eq!(decoded, sampled);
    }

    #[test]
    fn gpu_render_pipeline_and_pass_roundtrip() {
        let shader = GpuHandle {
            id: 10,
            kind: GpuHandleKind::ShaderModule,
            generation: 1,
        };
        let layout = GpuHandle {
            id: 11,
            kind: GpuHandleKind::PipelineLayout,
            generation: 1,
        };
        let texture_view = GpuHandle {
            id: 12,
            kind: GpuHandleKind::TextureView,
            generation: 1,
        };
        let pipeline = GpuHandle {
            id: 13,
            kind: GpuHandleKind::RenderPipeline,
            generation: 1,
        };
        let descriptor = GpuRenderPipelineDescriptor {
            label: Some("wire.render".to_string()),
            layout,
            vertex: GpuVertexState {
                module: shader,
                entry_point: "vs_main".to_string(),
                buffers: vec![GpuVertexBufferLayout {
                    array_stride: 16,
                    step_mode: GpuVertexStepMode::Vertex,
                    attributes: vec![GpuVertexAttribute {
                        format: GpuVertexFormat::Float32x4,
                        offset: 0,
                        shader_location: 0,
                    }],
                }],
            },
            primitive: GpuPrimitiveState {
                topology: GpuPrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: GpuFrontFace::Ccw,
                cull_mode: Some(GpuFace::Back),
            },
            depth_stencil: Some(GpuDepthStencilState {
                format: GpuTextureFormat::Depth32Float,
                depth_write_enabled: true,
                depth_compare: GpuCompareFunction::LessEqual,
            }),
            multisample: GpuMultisampleState {
                count: 1,
                mask: !0,
                alpha_to_coverage_enabled: false,
            },
            fragment: Some(GpuFragmentState {
                module: shader,
                entry_point: "fs_main".to_string(),
                targets: vec![Some(GpuColorTargetState {
                    format: GpuTextureFormat::Rgba8Unorm,
                    blend: None,
                    write_mask: GpuColorWriteMask::ALL,
                })],
            }),
        };

        let request = WireCommandRuntimeRequest::GpuCreateCachedRenderPipeline {
            id: 77,
            descriptor: descriptor.clone(),
        };
        let decoded: WireCommandRuntimeRequest = decode(&encode(&request).unwrap()).unwrap();
        match decoded {
            WireCommandRuntimeRequest::GpuCreateCachedRenderPipeline {
                id,
                descriptor: got,
            } => {
                assert_eq!(id, 77);
                assert_eq!(got, descriptor);
            }
            _ => panic!("unexpected render pipeline request"),
        }

        let command = GpuBatchCommand::RenderPass {
            descriptor: GpuRenderPassDescriptor {
                label: Some("wire.pass".to_string()),
                color_attachments: vec![Some(patinae_scene::GpuRenderPassColorAttachment {
                    view: texture_view,
                    ops: GpuColorOperations {
                        load: GpuColorLoadOp::Clear(GpuColor {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 1.0,
                        }),
                        store: GpuStoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(
                    patinae_scene::GpuRenderPassDepthStencilAttachment {
                        view: texture_view,
                        depth_ops: Some(GpuDepthOperations {
                            load: GpuDepthLoadOp::Clear(1.0),
                            store: GpuStoreOp::Store,
                        }),
                    },
                ),
            },
            commands: vec![
                GpuRenderPassCommand::SetPipeline { pipeline },
                GpuRenderPassCommand::Draw {
                    vertex_start: 0,
                    vertex_count: 3,
                    instance_start: 0,
                    instance_count: 1,
                },
            ],
        };
        let decoded: GpuBatchCommand = decode(&encode(&command).unwrap()).unwrap();
        assert_eq!(decoded, command);
    }
}
