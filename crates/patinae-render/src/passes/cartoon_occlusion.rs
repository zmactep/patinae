//! Conservative Hi-Z cluster occlusion for opaque full-visibility cartoon draws.
//!
//! Splits the cartoon triangle stream into fixed 96-vertex
//! (32-triangle) object-space clusters, builds an odd-dimension-safe MAX depth
//! pyramid from the scene depth buffer, classifies clusters against the live
//! `FrameUniforms` bind group, and compacts surviving cluster IDs in
//! deterministic reverse order for `CompareFunction::LessEqual` vertex pulling.

use wgpu::util::DeviceExt;

use crate::compute::cartoon_occlusion::CartoonOcclusionCompute;
use crate::compute::split_1d_dispatch;
use crate::context::RenderContext;
use crate::memory::{buffer_usage, estimate_texture_bytes, GpuMemoryUsage};
use crate::pipelines::cartoon::OccludedCartoonPipeline;
use crate::pipelines::TrianglePipelines;
#[cfg(test)]
use crate::representations::mesh::StdVertex;
use crate::scene_store::SceneStoreLayout;

/// Vertices per occlusion cluster (32 triangles).
const CARTOON_CLUSTER_VERTS: u32 = 96;
/// Maximum number of Hi-Z mip levels.
const HIZ_MIPS: u32 = 8;
/// Fine-level Hi-Z refinement steps below the coarse 2×2 lookup mip.
const HIZ_REFINE_LEVELS: u32 = 2;
/// Clusters classified per workgroup (matches `@workgroup_size(64)` in WGSL).
const PAGE_CLUSTERS: u32 = 64;
/// Byte size of `ClusterBox` (`bmin: vec4<f32>, bmax: vec4<f32>`).
const CLUSTER_BOX_BYTES: u64 = 32;
/// Byte size of `DrawIndirectArgs` (`[u32; 4]`).
const DRAW_INDIRECT_BYTES: u64 = 16;

struct DepthPyramid {
    width: u32,
    height: u32,
    mip_count: u32,
    depth_view: wgpu::TextureView,
    texture: wgpu::Texture,
    full_view: wgpu::TextureView,
    from_depth_bg: wgpu::BindGroup,
    downsample_bgs: Vec<(u32, u32, wgpu::BindGroup)>,
}

/// Per-representation GPU buffers for conservative Hi-Z cluster occlusion.
pub(crate) struct CartoonClusters {
    depth_pyramid: wgpu::TextureView,
    num_pages: u32,
    boxes_buf: wgpu::Buffer,
    local_meta_buf: wgpu::Buffer,
    page_offsets_buf: wgpu::Buffer,
    visible_clusters_buf: wgpu::Buffer,
    indirect_args_buf: wgpu::Buffer,
    aabb_meta_buf: wgpu::Buffer,
    cull_meta_buf: wgpu::Buffer,
    scan_meta_buf: wgpu::Buffer,
    pull_meta_buf: wgpu::Buffer,
    classify_bg: wgpu::BindGroup,
    scan_bg: wgpu::BindGroup,
    compact_bg: wgpu::BindGroup,
    pull_bg: wgpu::BindGroup,
}

impl CartoonClusters {
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(3, &self.pull_bg, &[]);
        pass.draw_indirect(&self.indirect_args_buf, 0);
    }

    pub(crate) fn memory_usage(&self) -> GpuMemoryUsage {
        let mut usage = GpuMemoryUsage::default();
        usage.add(buffer_usage(&self.boxes_buf));
        usage.add(buffer_usage(&self.local_meta_buf));
        usage.add(buffer_usage(&self.page_offsets_buf));
        usage.add(buffer_usage(&self.visible_clusters_buf));
        usage.add(buffer_usage(&self.indirect_args_buf));
        usage.add(buffer_usage(&self.aabb_meta_buf));
        usage.add(buffer_usage(&self.cull_meta_buf));
        usage.add(buffer_usage(&self.scan_meta_buf));
        usage.add(buffer_usage(&self.pull_meta_buf));
        usage
    }
}

/// Viewport-wide pipelines and depth pyramid for conservative cartoon occlusion.
pub(crate) struct CartoonOcclusionPass {
    compute: CartoonOcclusionCompute,
    draw: OccludedCartoonPipeline,
    pyramid: Option<DepthPyramid>,
}

impl CartoonOcclusionPass {
    pub(crate) fn new(
        ctx: &RenderContext,
        scene_layout: &SceneStoreLayout,
        cartoon: &TrianglePipelines,
    ) -> Self {
        Self {
            compute: CartoonOcclusionCompute::new(ctx),
            draw: OccludedCartoonPipeline::new(ctx, scene_layout, cartoon),
            pyramid: None,
        }
    }

    pub(crate) fn prepare_depth(
        &mut self,
        device: &wgpu::Device,
        depth_view: &wgpu::TextureView,
        width: u32,
        height: u32,
    ) -> bool {
        if width == 0 || height == 0 {
            return false;
        }
        let pyramid_matches = self.pyramid.as_ref().is_some_and(|pyr| {
            pyr.width == width && pyr.height == height && pyr.depth_view == *depth_view
        });
        if !pyramid_matches {
            self.pyramid = Some(create_depth_pyramid(
                device,
                &self.compute,
                depth_view,
                width,
                height,
            ));
        }
        true
    }

    /// Drop the pyramid and report whether its per-representation bindings need releasing.
    pub(crate) fn clear_depth_cache(&mut self) -> bool {
        self.pyramid.take().is_some()
    }

    /// Reuse the cluster bounds for unchanged geometry; only classification binds the depth view.
    pub(crate) fn prepare_clusters(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        device: &wgpu::Device,
        geometry: (&wgpu::Buffer, &wgpu::Buffer),
        vertex_count: u32,
        params: &wgpu::Buffer,
        clusters: &mut Option<CartoonClusters>,
    ) -> bool {
        let (vertices, indices) = geometry;
        let pipelines = &self.compute;
        let Some(pyramid) = self.pyramid.as_ref() else {
            return false;
        };
        let num_clusters = vertex_count.div_ceil(CARTOON_CLUSTER_VERTS);
        let num_pages = num_clusters.div_ceil(PAGE_CLUSTERS);
        if num_clusters == 0
            || !within_device_limits(device.limits(), vertices.size(), num_clusters, num_pages)
        {
            *clusters = None;
            return false;
        }

        if let Some(occ) = clusters.as_mut() {
            if occ.depth_pyramid == pyramid.full_view {
                return true;
            }
            // Viewport or depth view changed while geometry remained intact:
            // keep AABBs and rebind only the classification resources against
            // the new pyramid.
            let cull_meta_buf = create_meta_buf(
                device,
                "patinae.cartoon.occlusion.cull_meta",
                [
                    num_clusters,
                    pyramid.mip_count,
                    HIZ_REFINE_LEVELS,
                    num_pages,
                ],
            );
            occ.classify_bg = create_classify_bind_group(
                device,
                &pipelines.classify_bgl,
                &cull_meta_buf,
                &pyramid.full_view,
                &occ.boxes_buf,
                &occ.local_meta_buf,
                &occ.page_offsets_buf,
            );
            occ.cull_meta_buf = cull_meta_buf;
            occ.depth_pyramid = pyramid.full_view.clone();
            return true;
        }

        let boxes_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.occlusion.boxes"),
            size: u64::from(num_clusters) * CLUSTER_BOX_BYTES,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let local_meta_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.occlusion.local_meta"),
            size: u64::from(num_clusters) * 4,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let page_offsets_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.occlusion.page_offsets"),
            size: u64::from(num_pages) * 4,
            usage: wgpu::BufferUsages::STORAGE,
            mapped_at_creation: false,
        });
        let visible_clusters_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.occlusion.visible_clusters"),
            size: u64::from(num_clusters) * 4,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let indirect_args_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("patinae.cartoon.occlusion.indirect_args"),
            size: DRAW_INDIRECT_BYTES,
            usage: wgpu::BufferUsages::STORAGE
                | wgpu::BufferUsages::INDIRECT
                | wgpu::BufferUsages::COPY_SRC
                | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let aabb_meta_buf = create_meta_buf(
            device,
            "patinae.cartoon.occlusion.aabb_meta",
            [vertex_count, CARTOON_CLUSTER_VERTS, num_clusters, 0],
        );
        let cull_meta_buf = create_meta_buf(
            device,
            "patinae.cartoon.occlusion.cull_meta",
            [
                num_clusters,
                pyramid.mip_count,
                HIZ_REFINE_LEVELS,
                num_pages,
            ],
        );
        let scan_meta_buf = create_meta_buf(
            device,
            "patinae.cartoon.occlusion.scan_meta",
            [num_clusters, CARTOON_CLUSTER_VERTS, num_pages, 0],
        );
        let pull_meta_buf = create_meta_buf(
            device,
            "patinae.cartoon.occlusion.pull_meta",
            [vertex_count, CARTOON_CLUSTER_VERTS, 0, 0],
        );

        let aabb_bg = buffer_bind_group(
            device,
            "patinae.cartoon.occlusion.aabb_bg",
            &pipelines.build_aabbs.get_bind_group_layout(0),
            &[
                (1, vertices),
                (2, &boxes_buf),
                (3, &aabb_meta_buf),
                (4, indices),
            ],
        );
        let classify_bg = create_classify_bind_group(
            device,
            &pipelines.classify_bgl,
            &cull_meta_buf,
            &pyramid.full_view,
            &boxes_buf,
            &local_meta_buf,
            &page_offsets_buf,
        );
        let scan_bg = buffer_bind_group(
            device,
            "patinae.cartoon.occlusion.scan_bg",
            &pipelines.hiz_scan_pages.get_bind_group_layout(0),
            &[
                (30, &scan_meta_buf),
                (31, &page_offsets_buf),
                (32, &indirect_args_buf),
            ],
        );
        let compact_bg = buffer_bind_group(
            device,
            "patinae.cartoon.occlusion.compact_bg",
            &pipelines.hiz_compact.get_bind_group_layout(0),
            &[
                (40, &scan_meta_buf),
                (41, &local_meta_buf),
                (42, &page_offsets_buf),
                (43, &indirect_args_buf),
                (44, &visible_clusters_buf),
            ],
        );
        let pull_bg = buffer_bind_group(
            device,
            "patinae.cartoon.occlusion.pull_bg",
            &self.draw.layout,
            &[
                (0, params),
                (1, vertices),
                (2, &visible_clusters_buf),
                (3, &pull_meta_buf),
                (4, indices),
            ],
        );

        let (wg_x, wg_y) = split_1d_dispatch(num_pages);
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("patinae.cartoon.occlusion.build_aabbs"),
                timestamp_writes: None,
            });
            pass.set_pipeline(&pipelines.build_aabbs);
            pass.set_bind_group(0, &aabb_bg, &[]);
            pass.dispatch_workgroups(wg_x, wg_y, 1);
        }

        *clusters = Some(CartoonClusters {
            depth_pyramid: pyramid.full_view.clone(),
            num_pages,
            boxes_buf,
            local_meta_buf,
            page_offsets_buf,
            visible_clusters_buf,
            indirect_args_buf,
            aabb_meta_buf,
            cull_meta_buf,
            scan_meta_buf,
            pull_meta_buf,
            classify_bg,
            scan_bg,
            compact_bg,
            pull_bg,
        });
        true
    }

    /// Records the odd-dimension-safe MAX depth pyramid build from the bound
    /// scene depth buffer.
    pub(crate) fn record_depth_pyramid(&self, encoder: &mut wgpu::CommandEncoder) {
        let pipelines = &self.compute;
        let pyr = self.pyramid.as_ref().expect("prepared depth pyramid");
        let mip0_w = (pyr.width / 2).max(1);
        let mip0_h = (pyr.height / 2).max(1);

        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("patinae.cartoon.occlusion.hiz_pyramid"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipelines.hiz_from_depth);
        pass.set_bind_group(0, &pyr.from_depth_bg, &[]);
        pass.dispatch_workgroups(mip0_w.div_ceil(8), mip0_h.div_ceil(8), 1);

        pass.set_pipeline(&pipelines.hiz_downsample);
        for (dst_w, dst_h, bg) in &pyr.downsample_bgs {
            pass.set_bind_group(0, bg, &[]);
            pass.dispatch_workgroups(dst_w.div_ceil(8), dst_h.div_ceil(8), 1);
        }
    }

    /// Records cluster classification, page prefix scan, and reverse compaction
    /// for `rep` against the live `frame_bind_group`.
    ///
    /// Assumes an identity object model matrix; callers must fall back to the
    /// stock draw path for transformed objects.
    pub(crate) fn record_cull(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        frame_bind_group: &wgpu::BindGroup,
        occ: &CartoonClusters,
    ) {
        let pipelines = &self.compute;
        let (wg_x, wg_y) = split_1d_dispatch(occ.num_pages);
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("patinae.cartoon.occlusion.cull"),
            timestamp_writes: None,
        });
        pass.set_pipeline(&pipelines.hiz_classify);
        pass.set_bind_group(0, frame_bind_group, &[]);
        pass.set_bind_group(1, &occ.classify_bg, &[]);
        pass.dispatch_workgroups(wg_x, wg_y, 1);

        pass.set_pipeline(&pipelines.hiz_scan_pages);
        pass.set_bind_group(0, &occ.scan_bg, &[]);
        pass.dispatch_workgroups(1, 1, 1);

        pass.set_pipeline(&pipelines.hiz_compact);
        pass.set_bind_group(0, &occ.compact_bg, &[]);
        pass.dispatch_workgroups(wg_x, wg_y, 1);
    }

    /// Returns the lazily compiled reverse-order `LessEqual` draw pipeline.
    pub(crate) fn draw_pipeline(&self) -> &wgpu::RenderPipeline {
        &self.draw.pipeline
    }

    /// Reports GPU memory owned by the Hi-Z depth pyramid.
    pub(crate) fn memory_usage(&self) -> GpuMemoryUsage {
        self.pyramid
            .as_ref()
            .map(|pyr| {
                GpuMemoryUsage::allocation(estimate_texture_bytes(
                    pyr.texture.size(),
                    pyr.texture.dimension(),
                    pyr.texture.format(),
                    pyr.texture.mip_level_count(),
                    pyr.texture.sample_count(),
                ))
            })
            .unwrap_or_default()
    }
}

fn within_device_limits(
    limits: wgpu::Limits,
    vertex_buf_bytes: u64,
    num_clusters: u32,
    num_pages: u32,
) -> bool {
    let storage_limit = limits
        .max_buffer_size
        .min(limits.max_storage_buffer_binding_size);
    let boxes_bytes = u64::from(num_clusters) * CLUSTER_BOX_BYTES;
    let per_cluster_u32_bytes = u64::from(num_clusters) * 4;
    let page_bytes = u64::from(num_pages) * 4;
    if vertex_buf_bytes > storage_limit
        || boxes_bytes > storage_limit
        || per_cluster_u32_bytes > storage_limit
        || page_bytes > storage_limit
    {
        return false;
    }
    let (wg_x, wg_y) = split_1d_dispatch(num_pages);
    let max_wg = limits.max_compute_workgroups_per_dimension;
    wg_x <= max_wg && wg_y <= max_wg
}

fn buffer_bind_group(
    device: &wgpu::Device,
    label: &str,
    layout: &wgpu::BindGroupLayout,
    bindings: &[(u32, &wgpu::Buffer)],
) -> wgpu::BindGroup {
    let entries: Vec<wgpu::BindGroupEntry<'_>> = bindings
        .iter()
        .map(|&(binding, buffer)| wgpu::BindGroupEntry {
            binding,
            resource: buffer.as_entire_binding(),
        })
        .collect();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some(label),
        layout,
        entries: &entries,
    })
}

fn create_meta_buf(device: &wgpu::Device, label: &str, values: [u32; 4]) -> wgpu::Buffer {
    device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some(label),
        contents: bytemuck::bytes_of(&values),
        usage: wgpu::BufferUsages::UNIFORM,
    })
}

fn create_classify_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    cull_meta_buf: &wgpu::Buffer,
    hiz_full_view: &wgpu::TextureView,
    boxes_buf: &wgpu::Buffer,
    local_meta_buf: &wgpu::Buffer,
    page_offsets_buf: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("patinae.cartoon.occlusion.classify_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: cull_meta_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(hiz_full_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: boxes_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: local_meta_buf.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: page_offsets_buf.as_entire_binding(),
            },
        ],
    })
}

fn create_depth_pyramid(
    device: &wgpu::Device,
    pipelines: &CartoonOcclusionCompute,
    depth_view: &wgpu::TextureView,
    width: u32,
    height: u32,
) -> DepthPyramid {
    let mip0_w = (width / 2).max(1);
    let mip0_h = (height / 2).max(1);
    let max_dim = mip0_w.max(mip0_h);
    let full_mips = 32 - max_dim.leading_zeros();
    let mip_count = full_mips.clamp(1, HIZ_MIPS);

    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("patinae.cartoon.occlusion.hiz_pyramid"),
        size: wgpu::Extent3d {
            width: mip0_w,
            height: mip0_h,
            depth_or_array_layers: 1,
        },
        mip_level_count: mip_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::STORAGE_BINDING,
        view_formats: &[],
    });

    let full_view = texture.create_view(&wgpu::TextureViewDescriptor {
        label: Some("patinae.cartoon.occlusion.hiz_full_view"),
        base_mip_level: 0,
        mip_level_count: Some(mip_count),
        ..Default::default()
    });
    let mip_views: Vec<wgpu::TextureView> = (0..mip_count)
        .map(|mip| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some("patinae.cartoon.occlusion.hiz_mip_view"),
                base_mip_level: mip,
                mip_level_count: Some(1),
                ..Default::default()
            })
        })
        .collect();

    let from_depth_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("patinae.cartoon.occlusion.from_depth_bg"),
        layout: &pipelines.hiz_from_depth.get_bind_group_layout(0),
        entries: &[
            wgpu::BindGroupEntry {
                binding: 10,
                resource: wgpu::BindingResource::TextureView(depth_view),
            },
            wgpu::BindGroupEntry {
                binding: 11,
                resource: wgpu::BindingResource::TextureView(&mip_views[0]),
            },
        ],
    });

    let mut downsample_bgs = Vec::with_capacity(mip_count.saturating_sub(1) as usize);
    let mut dst_w = mip0_w;
    let mut dst_h = mip0_h;
    for mip in 1..mip_count {
        dst_w = (dst_w / 2).max(1);
        dst_h = (dst_h / 2).max(1);
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("patinae.cartoon.occlusion.downsample_bg"),
            layout: &pipelines.hiz_downsample.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 12,
                    resource: wgpu::BindingResource::TextureView(&mip_views[(mip - 1) as usize]),
                },
                wgpu::BindGroupEntry {
                    binding: 13,
                    resource: wgpu::BindingResource::TextureView(&mip_views[mip as usize]),
                },
            ],
        });
        downsample_bgs.push((dst_w, dst_h, bg));
    }

    DepthPyramid {
        width,
        height,
        mip_count,
        depth_view: depth_view.clone(),
        texture,
        full_view,
        from_depth_bg,
        downsample_bgs,
    }
}

#[cfg(test)]
struct TestGeometry {
    indices: wgpu::Buffer,
    vertices: wgpu::Buffer,
    count: u32,
    params: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    clusters: Option<CartoonClusters>,
}

#[cfg(test)]
impl TestGeometry {
    fn new(
        device: &wgpu::Device,
        data: &[StdVertex],
        layout: &crate::pipelines::cartoon::CartoonParamsLayout,
    ) -> Self {
        let vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(data),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX,
        });
        let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::bytes_of(&crate::pipelines::cartoon::CartoonParams::default()),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind_group = buffer_bind_group(
            device,
            "test.cartoon",
            &layout.bind_group_layout,
            &[(0, &params)],
        );
        let indices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: None,
            contents: bytemuck::cast_slice(&(0..data.len() as u32).collect::<Vec<_>>()),
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDEX,
        });
        Self {
            vertices,
            indices,
            count: data.len() as u32,
            params,
            bind_group,
            clusters: None,
        }
    }

    fn draw(&self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_bind_group(3, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        pass.set_index_buffer(self.indices.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..self.count, 0, 0..1);
    }

    fn prepare(
        &mut self,
        pass: &CartoonOcclusionPass,
        encoder: &mut wgpu::CommandEncoder,
        device: &wgpu::Device,
    ) -> bool {
        pass.prepare_clusters(
            encoder,
            device,
            (&self.vertices, &self.indices),
            self.count,
            &self.params,
            &mut self.clusters,
        )
    }
}

#[cfg(test)]
fn request_test_context() -> RenderContext {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("request GPU adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("patinae.cartoon.occlusion.test_device"),
        ..Default::default()
    }))
    .expect("request GPU device");
    RenderContext::new(
        std::sync::Arc::new(device),
        std::sync::Arc::new(queue),
        wgpu::TextureFormat::Rgba8Unorm,
    )
}

#[cfg(test)]
fn test_identity_frame(width: u32, height: u32) -> crate::uniforms::FrameUniforms {
    let mut u = crate::uniforms::FrameUniforms::default();
    u.set_viewport(width, height);
    // Flat ambient lighting so atom colors read back deterministically.
    u.light_intensity = [1.0, 0.0, 0.0, 0.0];
    u.light_counts = [0.0; 4];
    u
}

/// Builds a vertex for `test_identity_frame`, whose projection is identity.
///
/// `pos[2]` is a standard-depth fraction: `0` is the near plane, `1` the far
/// plane and negative values lie in front of the near plane. It is mapped onto
/// `MAIN_DEPTH`, so every fixture keeps its physical meaning.
#[cfg(test)]
fn test_std_vertex(pos: [f32; 3], group_id: u32) -> StdVertex {
    let range = crate::frame::MAIN_DEPTH;
    let z = range.near() + pos[2] * (range.far() - range.near());
    StdVertex {
        position: [pos[0], pos[1], z],
        normal_oct: 0,
        group_id,
        flags: 0,
    }
}

#[cfg(test)]
fn test_color_pass<'a>(
    encoder: &'a mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    clear: bool,
) -> wgpu::RenderPass<'a> {
    let color_load = if clear {
        wgpu::LoadOp::Clear(wgpu::Color::BLACK)
    } else {
        wgpu::LoadOp::Load
    };
    let depth_load = if clear {
        crate::frame::MAIN_DEPTH.clear()
    } else {
        wgpu::LoadOp::Load
    };
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: color_load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth,
            stencil_ops: None,
            depth_ops: Some(wgpu::Operations {
                load: depth_load,
                store: wgpu::StoreOp::Store,
            }),
        }),
        ..Default::default()
    })
}

#[cfg(test)]
struct TestTargets {
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth: wgpu::TextureView,
}

#[cfg(test)]
impl TestTargets {
    fn new(device: &wgpu::Device, width: u32, height: u32) -> Self {
        let target = |format, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
                view_formats: &[],
            })
        };
        let color = target(
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::COPY_SRC,
        );
        let color_view = color.create_view(&Default::default());
        let depth = target(
            crate::frame::DEPTH_FORMAT,
            wgpu::TextureUsages::TEXTURE_BINDING,
        )
        .create_view(&Default::default());
        Self {
            color,
            color_view,
            depth,
        }
    }

    fn pixels(&self, ctx: &RenderContext) -> Vec<u8> {
        crate::capture::read_texture_rgba(
            &ctx.device,
            &ctx.queue,
            &self.color,
            self.color.width(),
            self.color.height(),
            "test.cartoon.color",
        )
        .unwrap()
    }
}

#[cfg(test)]
fn build_test_scene_store(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    colors: &[[f32; 4]],
) -> (SceneStoreLayout, crate::scene_store::SceneStore, u32) {
    use crate::memory::SceneStoreGrowthPolicy;
    use crate::picking::ObjectId;
    use crate::render_input::{ColorLutEntry, RepColorLutEntry};
    use crate::scene_store::{AtomGpu, ObjectEntry, SceneStore, ALPHA_NO_OVERRIDE};

    let layout = SceneStoreLayout::new(device);
    let mut store = SceneStore::new();
    let obj_id = ObjectId(1);
    let n = colors.len() as u32;
    let slot = store.ensure_slot(obj_id, n, 0);
    let no_alpha = u32::from_le_bytes([ALPHA_NO_OVERRIDE; 4]);
    let atoms: Vec<AtomGpu> = (0..n)
        .map(|_| AtomGpu {
            vdw: 1.7,
            repr_flags: patinae_mol::RepMask::CARTOON.0,
            alpha_pack_a: no_alpha,
            alpha_pack_b: no_alpha,
        })
        .collect();
    let start = slot.atom_offset as usize;
    let end = start + n as usize;
    store.atoms.range_mut(start..end).copy_from_slice(&atoms);
    let lut: Vec<ColorLutEntry> = colors
        .iter()
        .map(|&col| ColorLutEntry::new(col, RepColorLutEntry::inherit_all()))
        .collect();
    store.color_lut.range_mut(start..end).copy_from_slice(&lut);
    store.write_obj_entry(
        slot.table_index,
        ObjectEntry {
            atom_offset: slot.atom_offset,
            atom_count: slot.atom_count,
            bond_offset: slot.bond_offset,
            bond_count: slot.bond_count,
            object_id: obj_id.0,
            flags: 0,
            _pad0: [0; 2],
            model_matrix: [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        },
    );
    store
        .flush(device, queue, &layout, SceneStoreGrowthPolicy::PowerOfTwo)
        .expect("flush test SceneStore");
    let offset = slot.dynamic_offset();
    (layout, store, offset)
}

#[test]
fn cartoon_occlusion_dispatch_and_limit_checks() {
    let tight_limits = wgpu::Limits {
        max_buffer_size: 1024,
        max_storage_buffer_binding_size: 1024,
        max_compute_workgroups_per_dimension: 65_535,
        ..Default::default()
    };
    assert!(within_device_limits(tight_limits.clone(), 512, 16, 1));
    assert!(
        !within_device_limits(tight_limits.clone(), 2048, 16, 1),
        "oversized vertex buffer must fall back"
    );
    assert!(
        !within_device_limits(tight_limits, 512, 64, 1),
        "oversized boxes buffer (64 * 32 > 1024) must fall back"
    );
}

#[test]
#[ignore = "requires real GPU"]
fn cartoon_occlusion_far_plane_guard_matches_stock_less() {
    let ctx = request_test_context();
    let width = 16u32;
    let height = 16u32;
    ctx.frame
        .upload(&ctx.queue, &test_identity_frame(width, height));

    let (scene_layout, store, obj_offset) =
        build_test_scene_store(&ctx.device, &ctx.queue, &[[1.0, 0.0, 0.0, 1.0]]);
    let params_layout = crate::pipelines::cartoon::CartoonParamsLayout::new(&ctx.device);
    let stock_pipe = TrianglePipelines::cartoon(&ctx, &scene_layout, &params_layout);

    // Full-screen triangle lying exactly on the far plane.
    let verts = [
        test_std_vertex([-1.0, -1.0, 1.0], 0),
        test_std_vertex([3.0, -1.0, 1.0], 0),
        test_std_vertex([-1.0, 3.0, 1.0], 0),
    ];
    let mut rep = TestGeometry::new(&ctx.device, &verts, &params_layout);

    let stock = TestTargets::new(&ctx.device, width, height);
    let candidate = TestTargets::new(&ctx.device, width, height);

    let mut enc = ctx.device.create_command_encoder(&Default::default());
    {
        let mut pass = test_color_pass(&mut enc, &stock.color_view, &stock.depth, true);
        pass.set_pipeline(&stock_pipe.filtered.opaque);
        pass.set_bind_group(0, &ctx.frame.bind_group, &[]);
        pass.set_bind_group(1, &ctx.lighting.bind_group, &[]);
        pass.set_bind_group(2, store.bind_group().expect("scene bg"), &[obj_offset]);
        rep.draw(&mut pass);
    }

    let mut occ = CartoonOcclusionPass::new(&ctx, &scene_layout, &stock_pipe);
    assert!(occ.prepare_depth(&ctx.device, &candidate.depth, width, height));
    assert!(rep.prepare(&occ, &mut enc, &ctx.device));
    // Force the single cluster visible via indirect args so the fragment
    // shader is actually invoked on the far plane (testing the fs guard directly).
    let occ_bufs = rep.clusters.as_ref().expect("occlusion buffers");
    ctx.queue.write_buffer(
        &occ_bufs.indirect_args_buf,
        0,
        bytemuck::cast_slice(&[CARTOON_CLUSTER_VERTS, 1u32, 0u32, 0u32]),
    );
    ctx.queue.write_buffer(
        &occ_bufs.visible_clusters_buf,
        0,
        bytemuck::cast_slice(&[0u32]),
    );
    {
        let mut pass = test_color_pass(&mut enc, &candidate.color_view, &candidate.depth, true);
        pass.set_pipeline(occ.draw_pipeline());
        pass.set_bind_group(0, &ctx.frame.bind_group, &[]);
        pass.set_bind_group(1, &ctx.lighting.bind_group, &[]);
        pass.set_bind_group(2, store.bind_group().expect("scene bg"), &[obj_offset]);
        rep.clusters.as_ref().unwrap().draw(&mut pass);
    }
    ctx.queue.submit([enc.finish()]);

    let px_stock = stock.pixels(&ctx);
    let px_occ = candidate.pixels(&ctx);
    let expected_clear: Vec<u8> = [0u8, 0, 0, 255].repeat((width * height) as usize);
    assert_eq!(px_stock, expected_clear);
    assert_eq!(
        px_occ, px_stock,
        "closer_or_equal pipeline must discard far-plane fragments to match stock closer"
    );
}

#[test]
#[ignore = "requires real GPU"]
fn cartoon_occlusion_coplanar_z_tie_matches_stock_order() {
    let ctx = request_test_context();
    let width = 32u32;
    let height = 32u32;
    ctx.frame
        .upload(&ctx.queue, &test_identity_frame(width, height));

    // Atom 0 = RED, Atom 1 = GREEN, Atom 2 = BLUE (occluder).
    let (scene_layout, store, obj_offset) = build_test_scene_store(
        &ctx.device,
        &ctx.queue,
        &[
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
        ],
    );
    let params_layout = crate::pipelines::cartoon::CartoonParamsLayout::new(&ctx.device);
    let stock_pipe = TrianglePipelines::cartoon(&ctx, &scene_layout, &params_layout);

    // 34 triangles = 102 vertices -> cluster 0 (full 32 tris) + cluster 1 (partial 2 tris).
    // Tri 0 (cluster 0, atom 0 = RED) covers the full screen at z = 0.5.
    // Tris 1..32 are degenerate off-screen filler.
    // Tri 33 (last tri in partial cluster 1, atom 1 = GREEN) overlaps the center at z = 0.5.
    // Under stock Less, Tri 0 (RED) wins over Tri 33 (GREEN).
    let mut cartoon_verts = Vec::with_capacity(34 * 3);
    cartoon_verts.extend_from_slice(&[
        test_std_vertex([-0.9, -0.9, 0.5], 0),
        test_std_vertex([0.9, -0.9, 0.5], 0),
        test_std_vertex([0.0, 0.9, 0.5], 0),
    ]);
    for _ in 1..33 {
        cartoon_verts.extend_from_slice(&[
            test_std_vertex([5.0, 5.0, 0.5], 0),
            test_std_vertex([5.1, 5.0, 0.5], 0),
            test_std_vertex([5.0, 5.1, 0.5], 0),
        ]);
    }
    cartoon_verts.extend_from_slice(&[
        test_std_vertex([-0.5, -0.5, 0.5], 1),
        test_std_vertex([0.5, -0.5, 0.5], 1),
        test_std_vertex([0.0, 0.5, 0.5], 1),
    ]);
    let mut cartoon_rep = TestGeometry::new(&ctx.device, &cartoon_verts, &params_layout);

    // "Surface" proxy (atom 2 = BLUE):
    // - Right half coplanar at z = 0.5 (stock Cartoon->Surface keeps Cartoon).
    // - Left-bottom quadrant in front at z = 0.25 (wins over Cartoon).
    let surface_verts = [
        test_std_vertex([0.0, -1.0, 0.5], 2),
        test_std_vertex([1.0, -1.0, 0.5], 2),
        test_std_vertex([1.0, 1.0, 0.5], 2),
        test_std_vertex([0.0, -1.0, 0.5], 2),
        test_std_vertex([1.0, 1.0, 0.5], 2),
        test_std_vertex([0.0, 1.0, 0.5], 2),
        test_std_vertex([-1.0, -1.0, 0.25], 2),
        test_std_vertex([0.0, -1.0, 0.25], 2),
        test_std_vertex([0.0, 0.0, 0.25], 2),
        test_std_vertex([-1.0, -1.0, 0.25], 2),
        test_std_vertex([0.0, 0.0, 0.25], 2),
        test_std_vertex([-1.0, 0.0, 0.25], 2),
    ];
    let surface_rep = TestGeometry::new(&ctx.device, &surface_verts, &params_layout);

    let stock = TestTargets::new(&ctx.device, width, height);
    let candidate = TestTargets::new(&ctx.device, width, height);

    let mut enc = ctx.device.create_command_encoder(&Default::default());
    // Reference: Cartoon (Less) -> Surface (Less).
    {
        let mut pass = test_color_pass(&mut enc, &stock.color_view, &stock.depth, true);
        pass.set_pipeline(&stock_pipe.filtered.opaque);
        pass.set_bind_group(0, &ctx.frame.bind_group, &[]);
        pass.set_bind_group(1, &ctx.lighting.bind_group, &[]);
        pass.set_bind_group(2, store.bind_group().expect("scene bg"), &[obj_offset]);
        cartoon_rep.draw(&mut pass);
        surface_rep.draw(&mut pass);
    }

    // Candidate: Surface (Less) -> Hi-Z + Cull -> Cartoon reverse (LessEqual).
    let mut occ = CartoonOcclusionPass::new(&ctx, &scene_layout, &stock_pipe);
    assert!(occ.prepare_depth(&ctx.device, &candidate.depth, width, height));
    assert!(cartoon_rep.prepare(&occ, &mut enc, &ctx.device));
    {
        let mut pass = test_color_pass(&mut enc, &candidate.color_view, &candidate.depth, true);
        pass.set_pipeline(&stock_pipe.filtered.opaque);
        pass.set_bind_group(0, &ctx.frame.bind_group, &[]);
        pass.set_bind_group(1, &ctx.lighting.bind_group, &[]);
        pass.set_bind_group(2, store.bind_group().expect("scene bg"), &[obj_offset]);
        surface_rep.draw(&mut pass);
    }
    occ.record_depth_pyramid(&mut enc);
    occ.record_cull(
        &mut enc,
        &ctx.frame.bind_group,
        cartoon_rep.clusters.as_ref().unwrap(),
    );
    {
        let mut pass = test_color_pass(&mut enc, &candidate.color_view, &candidate.depth, false);
        pass.set_pipeline(occ.draw_pipeline());
        pass.set_bind_group(0, &ctx.frame.bind_group, &[]);
        pass.set_bind_group(1, &ctx.lighting.bind_group, &[]);
        pass.set_bind_group(2, store.bind_group().expect("scene bg"), &[obj_offset]);
        cartoon_rep.clusters.as_ref().unwrap().draw(&mut pass);
    }
    ctx.queue.submit([enc.finish()]);

    let px_stock = stock.pixels(&ctx);
    let px_occ = candidate.pixels(&ctx);
    assert!(
        px_stock.as_chunks::<4>().0.iter().any(|p| p[0] > p[2]),
        "cartoon must be visible"
    );
    assert!(
        px_stock.as_chunks::<4>().0.iter().any(|p| p[2] > p[0]),
        "occluder must be visible"
    );
    assert!(
        px_stock == px_occ,
        "coplanar pixels must keep their original owners"
    );
}

#[test]
#[ignore = "requires real GPU"]
fn cartoon_occlusion_odd_viewport_near_plane_and_multi_camera_submit() {
    let ctx = request_test_context();
    let width = 17u32;
    let height = 13u32;
    let scene_layout = SceneStoreLayout::new(&ctx.device);
    let params_layout = crate::pipelines::cartoon::CartoonParamsLayout::new(&ctx.device);

    // Two distinct reps:
    // - `rep_center`: triangle at z = 0.5 in center of view.
    // - `rep_near`: triangle straddling z < 0 (near plane) -> must stay visible.
    let mut rep_center = TestGeometry::new(
        &ctx.device,
        &[
            test_std_vertex([-0.2, -0.2, 0.5], 0),
            test_std_vertex([0.2, -0.2, 0.5], 0),
            test_std_vertex([0.0, 0.2, 0.5], 0),
        ],
        &params_layout,
    );
    let mut rep_near = TestGeometry::new(
        &ctx.device,
        &[
            test_std_vertex([-0.2, -0.2, -0.5], 0),
            test_std_vertex([0.2, -0.2, 0.5], 0),
            test_std_vertex([0.0, 0.2, 0.5], 0),
        ],
        &params_layout,
    );

    let targets = TestTargets::new(&ctx.device, width, height);
    let cam_visible =
        crate::context::FrameResources::with_layout(&ctx.device, &ctx.frame.bind_group_layout);
    cam_visible.upload(&ctx.queue, &test_identity_frame(width, height));

    let cam_away =
        crate::context::FrameResources::with_layout(&ctx.device, &ctx.frame.bind_group_layout);
    let mut away_uniforms = test_identity_frame(width, height);
    // Shift X by +10 so the center cluster falls outside the frustum.
    away_uniforms.view[3][0] = 10.0;
    away_uniforms.view_proj = away_uniforms.view;
    cam_away.upload(&ctx.queue, &away_uniforms);

    let stock_pipe = TrianglePipelines::cartoon(&ctx, &scene_layout, &params_layout);
    let mut occ = CartoonOcclusionPass::new(&ctx, &scene_layout, &stock_pipe);
    assert!(occ.prepare_depth(&ctx.device, &targets.depth, width, height));

    let mut enc = ctx.device.create_command_encoder(&Default::default());
    drop(test_color_pass(
        &mut enc,
        &targets.color_view,
        &targets.depth,
        true,
    ));
    assert!(rep_center.prepare(&occ, &mut enc, &ctx.device));
    assert!(rep_near.prepare(&occ, &mut enc, &ctx.device));
    occ.record_depth_pyramid(&mut enc);

    // Encode two separate cameras in the SAME encoder before one submit().
    let snapshot = |label| crate::compute::readback_buffer(&ctx.device, label, 4);
    let snap_cam_a = snapshot("test.camera_a");
    let snap_cam_b = snapshot("test.camera_b");
    let snap_near = snapshot("test.near_plane");

    let center_indirect = &rep_center
        .clusters
        .as_ref()
        .expect("center occlusion")
        .indirect_args_buf;
    let near_indirect = &rep_near
        .clusters
        .as_ref()
        .expect("near occlusion")
        .indirect_args_buf;

    occ.record_cull(
        &mut enc,
        &cam_visible.bind_group,
        rep_center.clusters.as_ref().unwrap(),
    );
    enc.copy_buffer_to_buffer(center_indirect, 0, &snap_cam_a, 0, DRAW_INDIRECT_BYTES);

    occ.record_cull(
        &mut enc,
        &cam_away.bind_group,
        rep_center.clusters.as_ref().unwrap(),
    );
    enc.copy_buffer_to_buffer(center_indirect, 0, &snap_cam_b, 0, DRAW_INDIRECT_BYTES);

    occ.record_cull(
        &mut enc,
        &cam_visible.bind_group,
        rep_near.clusters.as_ref().unwrap(),
    );
    enc.copy_buffer_to_buffer(near_indirect, 0, &snap_near, 0, DRAW_INDIRECT_BYTES);
    ctx.queue.submit([enc.finish()]);

    let args_a = crate::compute::read_words(&ctx.device, &snap_cam_a).unwrap();
    let args_b = crate::compute::read_words(&ctx.device, &snap_cam_b).unwrap();
    let args_near = crate::compute::read_words(&ctx.device, &snap_near).unwrap();

    assert_eq!(args_a[1], 1, "camera A must see center cluster");
    assert_eq!(
        args_b[1], 0,
        "camera B must cull center cluster in the same submit"
    );
    assert_eq!(
        args_near[1], 1,
        "near-plane-straddling cluster must remain visible"
    );
}

#[test]
#[ignore = "requires real GPU"]
fn cartoon_occlusion_lifecycle_and_cache_invalidation() {
    let ctx = request_test_context();
    let scene_layout = SceneStoreLayout::new(&ctx.device);
    let params_layout = crate::pipelines::cartoon::CartoonParamsLayout::new(&ctx.device);
    let mut rep = TestGeometry::new(
        &ctx.device,
        &[
            test_std_vertex([-0.1, -0.1, 0.5], 0),
            test_std_vertex([0.1, -0.1, 0.5], 0),
            test_std_vertex([0.0, 0.1, 0.5], 0),
        ],
        &params_layout,
    );
    let depth1 = TestTargets::new(&ctx.device, 32, 32).depth;
    let depth2 = TestTargets::new(&ctx.device, 32, 32).depth;

    let stock_pipe = TrianglePipelines::cartoon(&ctx, &scene_layout, &params_layout);
    let mut occ = CartoonOcclusionPass::new(&ctx, &scene_layout, &stock_pipe);
    let mut enc = ctx.device.create_command_encoder(&Default::default());
    assert!(!rep.prepare(&occ, &mut enc, &ctx.device));
    assert!(occ.prepare_depth(&ctx.device, &depth1, 32, 32));
    assert!(rep.prepare(&occ, &mut enc, &ctx.device));
    let first = rep.clusters.as_ref().unwrap();
    let bounds = first.boxes_buf.clone();
    let binding = first.classify_bg.clone();
    assert!(occ.prepare_depth(&ctx.device, &depth1, 32, 32));
    assert!(rep.prepare(&occ, &mut enc, &ctx.device));
    assert_eq!(rep.clusters.as_ref().unwrap().classify_bg, binding);

    let pipeline = occ.draw_pipeline().clone();
    assert!(occ.clear_depth_cache());
    assert!(!occ.clear_depth_cache());
    assert!(!rep.prepare(&occ, &mut enc, &ctx.device));
    assert!(occ.prepare_depth(&ctx.device, &depth2, 32, 32));
    assert!(rep.prepare(&occ, &mut enc, &ctx.device));
    assert_eq!(occ.draw_pipeline(), &pipeline);
    let rebound = rep.clusters.as_ref().unwrap();
    assert_eq!(rebound.boxes_buf, bounds);
    assert_ne!(rebound.classify_bg, binding);
    ctx.queue.submit([enc.finish()]);
}
