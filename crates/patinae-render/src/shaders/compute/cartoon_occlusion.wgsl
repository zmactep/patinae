// Conservative Hi-Z cluster occlusion for cartoon representations.
//
// Entry points:
// - `build_cluster_aabbs`: one-time object-space AABB per 96-vertex cluster.
// - `hiz_from_depth` / `hiz_downsample`: odd-dimension-safe farthest-depth pyramid.
// - `hiz_classify`: frustum + Hi-Z test against the live `FrameUniforms` at
//   `@group(0) @binding(0)` with coarse + 2-level fine refinement.
// - `hiz_scan_pages`: exclusive prefix sum over 64-cluster pages + indirect args.
// - `hiz_compact`: deterministic reverse-order compaction of visible cluster IDs.

// {{INCLUDE_FRAME}}

const REFINE_TEXEL_CAP: u32 = 100u;

// Depth range of the main-camera depth buffer, supplied by the host from
// `MAIN_DEPTH`. The pyramid kernels bind no `FrameUniforms`, so they read the
// range from here; true means the near plane is at depth 1.
override DEPTH_REVERSED: bool;

fn hiz_farther(a: f32, b: f32) -> f32 {
    return select(max(a, b), min(a, b), DEPTH_REVERSED);
}

fn hiz_nearer(a: f32, b: f32) -> f32 {
    return select(min(a, b), max(a, b), DEPTH_REVERSED);
}

// True when depth `a` lies strictly beyond (farther than) depth `b`.
fn hiz_beyond(a: f32, b: f32) -> bool {
    return select((a > b), (a < b), DEPTH_REVERSED);
}

fn hiz_near_plane() -> f32 {
    return select(0.0, 1.0, DEPTH_REVERSED);
}

fn hiz_far_plane() -> f32 {
    return select(1.0, 0.0, DEPTH_REVERSED);
}

// {{INCLUDE_STD_VERTEX}}

struct ClusterBox {
    bmin: vec4<f32>,
    bmax: vec4<f32>,
};

struct DrawIndirectArgs {
    vertex_count: u32,
    instance_count: u32,
    first_vertex: u32,
    first_instance: u32,
};

// ── 1. Object-space cluster AABB build ───────────────────────────────────────

@group(0) @binding(1) var<storage, read> aabb_verts: array<StdVertex>;
@group(0) @binding(2) var<storage, read_write> aabb_boxes: array<ClusterBox>;
// (total_vertices, chunk_verts, num_clusters, 0)
@group(0) @binding(3) var<uniform> aabb_meta: vec4<u32>;

@group(0) @binding(4) var<storage, read> aabb_indices: array<u32>;

fn cluster_vertex(corner: u32) -> StdVertex {
    var vertex = corner;
    if aabb_meta.w != 0u { vertex = aabb_indices[corner]; }
    return aabb_verts[vertex];
}

@compute @workgroup_size(64)
fn build_cluster_aabbs(
    @builtin(workgroup_id) wgid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let cid = (wgid.x + wgid.y * groups.x) * 64u + lid.x;
    if cid >= aabb_meta.z {
        return;
    }
    let start_v = cid * aabb_meta.y;
    let end_v = min(start_v + aabb_meta.y, aabb_meta.x);
    if start_v >= end_v {
        aabb_boxes[cid] = ClusterBox(vec4<f32>(0.0), vec4<f32>(0.0));
        return;
    }

    let v0 = cluster_vertex(start_v);
    var bmin = vec3<f32>(v0.px, v0.py, v0.pz);
    var bmax = bmin;
    for (var vi = start_v + 1u; vi < end_v; vi = vi + 1u) {
        let v = cluster_vertex(vi);
        let p = vec3<f32>(v.px, v.py, v.pz);
        bmin = min(bmin, p);
        bmax = max(bmax, p);
    }
    aabb_boxes[cid] = ClusterBox(vec4<f32>(bmin, 0.0), vec4<f32>(bmax, 0.0));
}

// ── 2. Odd-dimension-safe farthest-depth Hi-Z pyramid ────────────────────────

@group(0) @binding(10) var depth_tex: texture_depth_2d;
@group(0) @binding(11) var hiz_mip0_dst: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn hiz_from_depth(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_dims = textureDimensions(hiz_mip0_dst);
    if gid.x >= dst_dims.x || gid.y >= dst_dims.y {
        return;
    }
    let src_dims = textureDimensions(depth_tex, 0);
    let bx = gid.x * 2u;
    let by = gid.y * 2u;
    let sx1 = min(bx + 1u, src_dims.x - 1u);
    let sy1 = min(by + 1u, src_dims.y - 1u);

    var m = textureLoad(depth_tex, vec2<i32>(i32(bx), i32(by)), 0);
    m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(sx1), i32(by)), 0));
    m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(bx), i32(sy1)), 0));
    m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(sx1), i32(sy1)), 0));

    let extra_x = (gid.x + 1u == dst_dims.x) && ((src_dims.x & 1u) != 0u) && (bx + 2u < src_dims.x);
    let extra_y = (gid.y + 1u == dst_dims.y) && ((src_dims.y & 1u) != 0u) && (by + 2u < src_dims.y);
    if extra_x {
        let sx2 = bx + 2u;
        m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(sx2), i32(by)), 0));
        m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(sx2), i32(sy1)), 0));
    }
    if extra_y {
        let sy2 = by + 2u;
        m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(bx), i32(sy2)), 0));
        m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(sx1), i32(sy2)), 0));
    }
    if extra_x && extra_y {
        m = hiz_farther(m, textureLoad(depth_tex, vec2<i32>(i32(bx + 2u), i32(by + 2u)), 0));
    }

    textureStore(hiz_mip0_dst, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(m, 0.0, 0.0, 0.0));
}

@group(0) @binding(12) var hiz_src: texture_2d<f32>;
@group(0) @binding(13) var hiz_dst: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8)
fn hiz_downsample(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_dims = textureDimensions(hiz_dst);
    if gid.x >= dst_dims.x || gid.y >= dst_dims.y {
        return;
    }
    let src_dims = textureDimensions(hiz_src, 0);
    let bx = gid.x * 2u;
    let by = gid.y * 2u;
    let sx1 = min(bx + 1u, src_dims.x - 1u);
    let sy1 = min(by + 1u, src_dims.y - 1u);

    var m = textureLoad(hiz_src, vec2<i32>(i32(bx), i32(by)), 0).r;
    m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(sx1), i32(by)), 0).r);
    m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(bx), i32(sy1)), 0).r);
    m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(sx1), i32(sy1)), 0).r);

    let extra_x = (gid.x + 1u == dst_dims.x) && ((src_dims.x & 1u) != 0u) && (bx + 2u < src_dims.x);
    let extra_y = (gid.y + 1u == dst_dims.y) && ((src_dims.y & 1u) != 0u) && (by + 2u < src_dims.y);
    if extra_x {
        let sx2 = bx + 2u;
        m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(sx2), i32(by)), 0).r);
        m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(sx2), i32(sy1)), 0).r);
    }
    if extra_y {
        let sy2 = by + 2u;
        m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(bx), i32(sy2)), 0).r);
        m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(sx1), i32(sy2)), 0).r);
    }
    if extra_x && extra_y {
        m = hiz_farther(m, textureLoad(hiz_src, vec2<i32>(i32(bx + 2u), i32(by + 2u)), 0).r);
    }

    textureStore(hiz_dst, vec2<i32>(i32(gid.x), i32(gid.y)), vec4<f32>(m, 0.0, 0.0, 0.0));
}

// ── 3. Cluster classification against live FrameUniforms (@group(0)) ─────────

// (num_clusters, mip_count, refine_levels, num_pages)
@group(1) @binding(0) var<uniform> cull_meta: vec4<u32>;
@group(1) @binding(1) var hiz_pyramid: texture_2d<f32>;
@group(1) @binding(2) var<storage, read> cull_boxes: array<ClusterBox>;
@group(1) @binding(3) var<storage, read_write> local_meta: array<u32>;
@group(1) @binding(4) var<storage, read_write> page_offsets: array<u32>;

// Farthest stored depth over a mip rectangle; the far plane when too large.
fn hiz_rect_far(mip: u32, mx0: u32, my0: u32, mx1: u32, my1: u32) -> f32 {
    let dims = textureDimensions(hiz_pyramid, i32(mip));
    let x0 = min(mx0 >> mip, dims.x - 1u);
    let x1 = min(mx1 >> mip, dims.x - 1u);
    let y0 = min(my0 >> mip, dims.y - 1u);
    let y1 = min(my1 >> mip, dims.y - 1u);
    if (x1 - x0 + 1u) * (y1 - y0 + 1u) > REFINE_TEXEL_CAP {
        return hiz_far_plane();
    }
    var m = hiz_near_plane();
    for (var y = y0; y <= y1; y = y + 1u) {
        for (var x = x0; x <= x1; x = x + 1u) {
            m = hiz_farther(m, textureLoad(hiz_pyramid, vec2<i32>(i32(x), i32(y)), i32(mip)).r);
        }
    }
    return m;
}

fn cluster_is_visible(b: ClusterBox) -> bool {
    let bmin = b.bmin.xyz;
    let bmax = b.bmax.xyz;

    var min_ndc = vec2<f32>(1e30, 1e30);
    var max_ndc = vec2<f32>(-1e30, -1e30);
    var nearest_z = select(1e30, -1e30, DEPTH_REVERSED);

    for (var c = 0u; c < 8u; c = c + 1u) {
        let p = vec3<f32>(
            select(bmin.x, bmax.x, (c & 1u) != 0u),
            select(bmin.y, bmax.y, (c & 2u) != 0u),
            select(bmin.z, bmax.z, (c & 4u) != 0u),
        );
        let view_pos = (frame.view * vec4<f32>(p, 1.0)).xyz;
        let clip = frame.proj * vec4<f32>(view_pos, 1.0);
        // Conservative near-plane guard: any corner behind or on the near plane
        // keeps the cluster visible.
        if clip.w <= 0.0 || clip_near_distance(clip) < 0.0 {
            return true;
        }
        let inv_w = 1.0 / clip.w;
        let ndc_xy = clip.xy * inv_w;
        let ndc_z = clip.z * inv_w;
        min_ndc = min(min_ndc, ndc_xy);
        max_ndc = max(max_ndc, ndc_xy);
        nearest_z = hiz_nearer(nearest_z, ndc_z);
    }

    if max_ndc.x < -1.0 || min_ndc.x > 1.0 || max_ndc.y < -1.0 || min_ndc.y > 1.0 {
        return false;
    }

    let u0 = clamp(min_ndc.x * 0.5 + 0.5, 0.0, 1.0);
    let u1 = clamp(max_ndc.x * 0.5 + 0.5, 0.0, 1.0);
    let v0 = clamp(0.5 - max_ndc.y * 0.5, 0.0, 1.0);
    let v1 = clamp(0.5 - min_ndc.y * 0.5, 0.0, 1.0);

    let vp = max(frame.viewport.xy, vec2<f32>(1.0, 1.0));
    let max_px = u32(vp.x) - 1u;
    let max_py = u32(vp.y) - 1u;
    let raw_px0 = u32(clamp(floor(u0 * vp.x), 0.0, vp.x - 1.0));
    let raw_px1 = u32(clamp(floor(u1 * vp.x), 0.0, vp.x - 1.0));
    let raw_py0 = u32(clamp(floor(v0 * vp.y), 0.0, vp.y - 1.0));
    let raw_py1 = u32(clamp(floor(v1 * vp.y), 0.0, vp.y - 1.0));
    // Expand by 1 pixel on each side so projection/rasterization ULP rounding
    // on pixel edges never misses an uncovered depth texel.
    let px0 = select(0u, raw_px0 - 1u, raw_px0 > 0u);
    let px1 = min(raw_px1 + 1u, max_px);
    let py0 = select(0u, raw_py0 - 1u, raw_py0 > 0u);
    let py1 = min(raw_py1 + 1u, max_py);

    let base_dims = textureDimensions(hiz_pyramid, 0);
    let mx0 = min(px0 >> 1u, base_dims.x - 1u);
    let mx1 = min(px1 >> 1u, base_dims.x - 1u);
    let my0 = min(py0 >> 1u, base_dims.y - 1u);
    let my1 = min(py1 >> 1u, base_dims.y - 1u);

    let span = max(mx1 - mx0 + 1u, my1 - my0 + 1u);
    let mip_count = cull_meta.y;
    var coarse_mip = 0u;
    if span > 1u {
        coarse_mip = min(31u - countLeadingZeros(span - 1u), mip_count - 1u);
    }

    // A small margin toward the camera plus a strict comparison preserves
    // coplanar and near-coplanar fragments against projection/interpolation
    // floating-point error. Reversed depth shrinks with distance, so its
    // margin is relative to the depth itself.
    let test_z = select(nearest_z - 1e-5, nearest_z * (1.0 + 1e-5), DEPTH_REVERSED);
    if hiz_beyond(test_z, hiz_rect_far(coarse_mip, mx0, my0, mx1, my1)) {
        return false;
    }

    let refine = cull_meta.z;
    if coarse_mip > 0u && refine > 0u {
        let fine_mip = coarse_mip - min(coarse_mip, refine);
        if hiz_beyond(test_z, hiz_rect_far(fine_mip, mx0, my0, mx1, my1)) {
            return false;
        }
    }

    return true;
}

var<workgroup> wg_flags: array<u32, 64>;

@compute @workgroup_size(64)
fn hiz_classify(
    @builtin(workgroup_id) wgid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let page_id = wgid.x + wgid.y * groups.x;
    let cid = page_id * 64u + lid.x;
    var is_live = 0u;
    if cid < cull_meta.x {
        if cluster_is_visible(cull_boxes[cid]) {
            is_live = 1u;
        }
    }

    wg_flags[lid.x] = is_live;
    workgroupBarrier();

    for (var step = 1u; step < 64u; step = step << 1u) {
        var add_val = 0u;
        if lid.x >= step {
            add_val = wg_flags[lid.x - step];
        }
        workgroupBarrier();
        wg_flags[lid.x] = wg_flags[lid.x] + add_val;
        workgroupBarrier();
    }

    let incl = wg_flags[lid.x];
    let excl = incl - is_live;
    if cid < cull_meta.x {
        local_meta[cid] = (excl << 1u) | is_live;
    }
    if lid.x == 63u && page_id < cull_meta.w {
        page_offsets[page_id] = incl;
    }
}

// ── 4. Page prefix sum + indirect args write ─────────────────────────────────

// (num_clusters, chunk_verts, num_pages, 0)
@group(0) @binding(30) var<uniform> scan_meta: vec4<u32>;
@group(0) @binding(31) var<storage, read_write> scan_pages: array<u32>;
@group(0) @binding(32) var<storage, read_write> indirect_args: DrawIndirectArgs;

var<workgroup> wg_page_sums: array<u32, 256>;

@compute @workgroup_size(256)
fn hiz_scan_pages(@builtin(local_invocation_id) lid: vec3<u32>) {
    let num_pages = scan_meta.z;
    let per_thread = (num_pages + 255u) / 256u;
    let start = lid.x * per_thread;
    let end = min(start + per_thread, num_pages);

    var local_sum = 0u;
    for (var p = start; p < end; p = p + 1u) {
        local_sum = local_sum + scan_pages[p];
    }
    wg_page_sums[lid.x] = local_sum;
    workgroupBarrier();

    for (var step = 1u; step < 256u; step = step << 1u) {
        var add_val = 0u;
        if lid.x >= step {
            add_val = wg_page_sums[lid.x - step];
        }
        workgroupBarrier();
        wg_page_sums[lid.x] = wg_page_sums[lid.x] + add_val;
        workgroupBarrier();
    }

    var acc = 0u;
    if lid.x > 0u {
        acc = wg_page_sums[lid.x - 1u];
    }
    for (var p = start; p < end; p = p + 1u) {
        let cnt = scan_pages[p];
        scan_pages[p] = acc;
        acc = acc + cnt;
    }

    if lid.x == 255u {
        indirect_args = DrawIndirectArgs(scan_meta.y, wg_page_sums[255u], 0u, 0u);
    }
}

// ── 5. Deterministic reverse compaction ──────────────────────────────────────

// (num_clusters, chunk_verts, num_pages, 0)
@group(0) @binding(40) var<uniform> compact_meta: vec4<u32>;
@group(0) @binding(41) var<storage, read> compact_local_meta: array<u32>;
@group(0) @binding(42) var<storage, read> compact_page_offsets: array<u32>;
@group(0) @binding(43) var<storage, read> compact_indirect_args: DrawIndirectArgs;
@group(0) @binding(44) var<storage, read_write> visible_clusters: array<u32>;

@compute @workgroup_size(64)
fn hiz_compact(
    @builtin(workgroup_id) wgid: vec3<u32>,
    @builtin(num_workgroups) groups: vec3<u32>,
    @builtin(local_invocation_id) lid: vec3<u32>,
) {
    let page_id = wgid.x + wgid.y * groups.x;
    let cid = page_id * 64u + lid.x;
    if cid >= compact_meta.x {
        return;
    }
    let mval = compact_local_meta[cid];
    if (mval & 1u) == 0u {
        return;
    }
    let total = compact_indirect_args.instance_count;
    let dst = compact_page_offsets[page_id] + (mval >> 1u);
    visible_clusters[(total - 1u) - dst] = cid;
}
