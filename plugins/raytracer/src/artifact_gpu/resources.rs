use patinae_plugin::prelude::ViewerLike;
use patinae_scene::{
    GpuBindGroupEntry, GpuBindGroupLayoutEntry, GpuBindingResource, GpuBindingType,
    GpuBufferBinding, GpuBufferBindingType, GpuBufferDescriptor, GpuBufferUsage, GpuDeviceLimits,
    GpuHandle, GpuShaderStages,
};

use super::layout::{
    ArtifactTriangle, BvhBuffers, PrimitiveBuffers, PrimitiveCounts, EMPTY_STORAGE_BYTES,
};
use crate::bvh::BvhNode;
use crate::primitive::{GpuCapsule, GpuCylinder, GpuSphere};

pub(super) fn storage_bytes_for<T>(count: u32, label: &str) -> Result<u64, String> {
    let element_size = std::mem::size_of::<T>() as u64;
    u64::from(count.max(1))
        .checked_mul(element_size)
        .ok_or_else(|| format!("{label} buffer size overflow"))
}

pub(super) fn storage_bytes_for_device<T>(
    count: u32,
    limits: &GpuDeviceLimits,
    label: &str,
) -> Result<u64, String> {
    let bytes = storage_bytes_for::<T>(count, label)?;
    checked_storage_buffer_size(bytes, limits, label)
}

fn storage_buffer<T>(
    viewer: &mut dyn ViewerLike,
    label: &str,
    count: u32,
    limits: &GpuDeviceLimits,
) -> Result<GpuHandle, String> {
    let size = storage_bytes_for_device::<T>(count, limits, label)?;
    create_buffer(viewer, label, size, storage_usage(), None)
}

pub(super) fn create_primitive_buffers(
    viewer: &mut dyn ViewerLike,
    counts: PrimitiveCounts,
    limits: &GpuDeviceLimits,
) -> Result<PrimitiveBuffers, String> {
    Ok(PrimitiveBuffers {
        spheres: storage_buffer::<GpuSphere>(
            viewer,
            "ray.artifact.spheres",
            counts.spheres,
            limits,
        )?,
        cylinders: storage_buffer::<GpuCylinder>(
            viewer,
            "ray.artifact.cylinders",
            counts.cylinders,
            limits,
        )?,
        capsules: storage_buffer::<GpuCapsule>(
            viewer,
            "ray.artifact.capsules",
            counts.capsules,
            limits,
        )?,
        triangles: storage_buffer::<ArtifactTriangle>(
            viewer,
            "ray.artifact.triangles",
            counts.triangles,
            limits,
        )?,
    })
}

pub(super) fn create_bvh_buffers(
    viewer: &mut dyn ViewerLike,
    node_count: u32,
    primitive_count: u32,
    limits: &GpuDeviceLimits,
) -> Result<BvhBuffers, String> {
    Ok(BvhBuffers {
        nodes: storage_buffer::<BvhNode>(viewer, "ray.artifact.bvh_nodes", node_count, limits)?,
        indices: storage_buffer::<u32>(
            viewer,
            "ray.artifact.bvh_indices",
            primitive_count,
            limits,
        )?,
    })
}

pub(super) fn checked_storage_buffer_size(
    size: u64,
    limits: &GpuDeviceLimits,
    label: &str,
) -> Result<u64, String> {
    let effective_size = size.max(EMPTY_STORAGE_BYTES);
    let limit = limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size);
    if effective_size > limit {
        return Err(format!(
            "{label} buffer size {effective_size} exceeds GPU storage buffer limit {limit}"
        ));
    }
    Ok(size)
}

pub(super) fn direct_draw_args_buffer(
    viewer: &mut dyn ViewerLike,
    label: &str,
    args: [u32; 4],
) -> Result<GpuHandle, String> {
    create_buffer(
        viewer,
        label,
        std::mem::size_of::<[u32; 4]>() as u64,
        storage_usage(),
        Some(bytemuck::cast_slice(&args).to_vec()),
    )
}

pub(super) fn create_buffer(
    viewer: &mut dyn ViewerLike,
    label: &str,
    size: u64,
    usage: GpuBufferUsage,
    initial_data: Option<Vec<u8>>,
) -> Result<GpuHandle, String> {
    viewer.gpu_create_buffer(
        GpuBufferDescriptor {
            label: Some(label.to_string()),
            size: size.max(EMPTY_STORAGE_BYTES),
            usage,
        },
        initial_data,
    )
}

pub(super) fn storage_usage() -> GpuBufferUsage {
    usage(&[
        GpuBufferUsage::STORAGE,
        GpuBufferUsage::COPY_SRC,
        GpuBufferUsage::COPY_DST,
    ])
}

pub(super) fn storage_indirect_usage() -> GpuBufferUsage {
    usage(&[
        GpuBufferUsage::STORAGE,
        GpuBufferUsage::COPY_SRC,
        GpuBufferUsage::COPY_DST,
        GpuBufferUsage::INDIRECT,
    ])
}

pub(super) fn uniform_usage() -> GpuBufferUsage {
    usage(&[GpuBufferUsage::UNIFORM, GpuBufferUsage::COPY_DST])
}

fn usage(parts: &[GpuBufferUsage]) -> GpuBufferUsage {
    parts
        .iter()
        .copied()
        .fold(GpuBufferUsage { bits: 0 }, GpuBufferUsage::union)
}

pub(super) fn storage_layout(binding: u32, ty: GpuBufferBindingType) -> GpuBindGroupLayoutEntry {
    GpuBindGroupLayoutEntry {
        binding,
        visibility: GpuShaderStages::COMPUTE,
        ty: GpuBindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
    }
}

pub(super) fn buffer_entry(
    binding: u32,
    buffer: GpuHandle,
    offset: u64,
    size: Option<u64>,
) -> GpuBindGroupEntry {
    GpuBindGroupEntry {
        binding,
        resource: GpuBindingResource::Buffer(GpuBufferBinding {
            buffer,
            offset,
            size,
        }),
    }
}

#[cfg(test)]
use crate::primitive::GpuTriangle;

#[cfg(test)]
use super::fixture_limits;

#[test]
fn typed_storage_buffers_keep_one_element_for_empty_arrays() {
    assert_eq!(
        storage_bytes_for::<GpuSphere>(0, "spheres").expect("sphere bytes"),
        std::mem::size_of::<GpuSphere>() as u64
    );
    assert_eq!(
        storage_bytes_for::<GpuCylinder>(0, "cylinders").expect("cylinder bytes"),
        std::mem::size_of::<GpuCylinder>() as u64
    );
    assert_eq!(
        storage_bytes_for::<GpuCapsule>(0, "capsules").expect("capsule bytes"),
        std::mem::size_of::<GpuCapsule>() as u64
    );
    assert_eq!(
        storage_bytes_for::<GpuTriangle>(0, "triangles").expect("triangle bytes"),
        std::mem::size_of::<GpuTriangle>() as u64
    );
    assert_eq!(
        storage_bytes_for::<ArtifactTriangle>(0, "artifact triangles")
            .expect("artifact triangle bytes"),
        std::mem::size_of::<ArtifactTriangle>() as u64
    );
}

#[test]
fn storage_indirect_usage_includes_indirect_for_gpu_written_dispatch_args() {
    let usage = storage_indirect_usage();

    assert!(usage.contains(GpuBufferUsage::STORAGE));
    assert!(usage.contains(GpuBufferUsage::INDIRECT));
    assert!(usage.contains(GpuBufferUsage::COPY_DST));
}

#[test]
fn artifact_triangle_storage_fits_reported_3j3q_visible_count() {
    let limits = fixture_limits(4_294_967_296, 2_147_483_647);
    let visible_triangles = 25_174_294;

    let compact_bytes = storage_bytes_for_device::<ArtifactTriangle>(
        visible_triangles,
        &limits,
        "ray artifact triangles",
    )
    .expect("compact artifact triangle storage fits");

    assert_eq!(compact_bytes, 2_013_943_520);
    assert!(storage_bytes_for_device::<GpuTriangle>(
        visible_triangles,
        &limits,
        "ray artifact triangles",
    )
    .unwrap_err()
    .contains(
        "ray artifact triangles buffer size 3222309632 exceeds GPU storage buffer limit 2147483647"
    ));
}

#[test]
fn storage_buffer_size_check_uses_storage_binding_limit() {
    let limits = fixture_limits(1024, 512);

    assert!(checked_storage_buffer_size(512, &limits, "test storage").is_ok());
    let err = checked_storage_buffer_size(513, &limits, "test storage").unwrap_err();

    assert!(err.contains("test storage buffer size 513 exceeds GPU storage buffer limit 512"));
}
