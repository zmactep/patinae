// Cartoon and ribbon triangles use the 24-byte StdVertex buffer. The vertex
// group_id identifies the object-local atom. Shading adds the object offset
// to look it up in the scene store.

// {{INCLUDE_FRAME}}
// {{INCLUDE_SCENE}}
// {{INCLUDE_WBOIT}}
// {{INCLUDE_LIGHTING}}
// {{INCLUDE_OCTAHEDRAL}}

struct CartoonParams {
    alpha_mul: f32,
    color_slot: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(3) @binding(0) var<uniform> cartoon_params: CartoonParams;

struct CartoonVertexInput {
    @location(0) position:    vec3<f32>,
    @location(1) normal_oct:  u32,
    @location(2) group_id:    u32,
    @location(3) flags:       u32,
};

struct VsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) view_pos:    vec3<f32>,
    @location(1) view_normal: vec3<f32>,
    @location(2) @interpolate(flat) group: u32,
    @location(3) @interpolate(flat) flags: u32,
    @location(4) world_pos: vec3<f32>,
};

// `flags` bit 0 — open mesh requests two-sided lighting (back-face normal
// flip). Set per-vertex on body / arrow / cap / shoulder geometry so the
// fragment shader lights both sides of those faces. Closed tubes
// (loops/helices from GPU compute) leave the bit clear and shade with the
// classic single-sided Lambert.
const FLAG_TWO_SIDED: u32 = 1u << 0u;
const CARTOON_COLOR_SLOT_CARTOON: u32 = 0u;
const CARTOON_COLOR_SLOT_RIBBON: u32 = 1u;

fn cartoon_base_color(global_id: u32) -> vec4<f32> {
    if cartoon_params.color_slot == CARTOON_COLOR_SLOT_RIBBON {
        return scene_ribbon_color(global_id);
    }
    return scene_cartoon_color(global_id);
}

fn cartoon_rep_bit() -> u32 {
    if cartoon_params.color_slot == CARTOON_COLOR_SLOT_RIBBON {
        return REP_BIT_RIBBON;
    }
    return REP_BIT_CARTOON;
}

fn cartoon_visible(atom: AtomGpu) -> bool {
    return scene_atom_in_rep(atom, cartoon_rep_bit());
}

// {{INCLUDE_STD_VERTEX}}

// Group 3 bindings 1..4 are statically referenced only by `vs_pull_reverse`,
// so the stock `vs_main` / `fs_opaque` pipelines keep the single-binding layout.
@group(3) @binding(1) var<storage, read> pull_verts: array<StdVertex>;
@group(3) @binding(2) var<storage, read> pull_clusters: array<u32>;
@group(3) @binding(3) var<uniform> pull_meta: vec4<u32>;

@group(3) @binding(4) var<storage, read> pull_indices: array<u32>;

fn cartoon_vs_out(position: vec3<f32>, normal_oct: u32, group_id: u32, flags: u32) -> VsOut {
    var out: VsOut;
    let world_pos = vec4<f32>(scene_position(position), 1.0);
    let view_pos = (frame.view * world_pos).xyz;
    out.clip_position = frame.proj * vec4<f32>(view_pos, 1.0);
    let world_n = scene_normal(oct_decode(normal_oct));
    let view_n = (frame.view * vec4<f32>(world_n, 0.0)).xyz;
    out.view_pos = view_pos;
    out.view_normal = view_n;
    out.group = group_id;
    out.flags = flags;
    out.world_pos = world_pos.xyz;
    return out;
}

fn cartoon_shade_opaque(input: VsOut, front_facing: bool, global_id: u32) -> vec4<f32> {
    var n = normalize(input.view_normal);
    if ((input.flags & FLAG_TWO_SIDED) != 0u) && !front_facing {
        n = -n;
    }
    let base = cartoon_base_color(global_id);
    let view_dir = -input.view_pos;
    var lit = classic_lighting(n, view_dir, base.rgb);
    lit = apply_shadow(lit, input.world_pos);
    lit = apply_fog(lit, -input.view_pos.z);
    lit = apply_depth_cue(lit, -input.view_pos.z);
    return vec4<f32>(lit, 1.0);
}

@vertex
fn vs_main(v: CartoonVertexInput) -> VsOut {
    return cartoon_vs_out(v.position, v.normal_oct, v.group_id, v.flags);
}

@vertex
fn vs_pull_reverse(
    @builtin(vertex_index) local_vid: u32,
    @builtin(instance_index) inst_id: u32,
) -> VsOut {
    let cid = pull_clusters[inst_id];
    let chunk_tris = pull_meta.y / 3u;
    let rev_tri = (chunk_tris - 1u) - (local_vid / 3u);
    let vid = cid * pull_meta.y + rev_tri * 3u + (local_vid % 3u);
    if vid >= pull_meta.x {
        var out: VsOut;
        out.clip_position = vec4<f32>(2.0, 2.0, 2.0, 1.0);
        out.view_pos = vec3<f32>(0.0, 0.0, -1.0);
        out.view_normal = vec3<f32>(0.0, 0.0, 1.0);
        out.group = 0u;
        out.flags = 0u;
        out.world_pos = vec3<f32>(0.0, 0.0, 0.0);
        return out;
    }
    var vertex = vid;
    if pull_meta.w != 0u { vertex = pull_indices[vid]; }
    let v = pull_verts[vertex];
    return cartoon_vs_out(vec3<f32>(v.px, v.py, v.pz), v.normal_oct, v.group_id, v.flags);
}

@fragment
fn fs_main(input: VsOut, @builtin(front_facing) front_facing: bool) -> TranslucentOut {
    let global_id = obj.atom_offset + input.group;
    if !scene_in_subset(global_id) { discard; }
    let atom = scene_atom(global_id);
    if !cartoon_visible(atom) {
        discard;
    }
    var n = normalize(input.view_normal);
    if ((input.flags & FLAG_TWO_SIDED) != 0u) && !front_facing {
        n = -n;
    }
    let base = cartoon_base_color(global_id);
    let view_dir = -input.view_pos;
    var lit = classic_lighting(n, view_dir, base.rgb);
    lit = apply_shadow(lit, input.world_pos);
    lit = apply_fog(lit, -input.view_pos.z);
    lit = apply_depth_cue(lit, -input.view_pos.z);
    let alpha_mul = scene_atom_cartoon_alpha(atom, cartoon_params.alpha_mul);
    let alpha = base.a * alpha_mul;
    let z_view = -input.view_pos.z;
    return write_translucent(lit, alpha, z_view, frame.clip.w);
}

@fragment
fn fs_opaque(input: VsOut, @builtin(front_facing) front_facing: bool) -> @location(0) vec4<f32> {
    let global_id = obj.atom_offset + input.group;
    if !scene_in_subset(global_id) { discard; }
    let atom = scene_atom(global_id);
    if !cartoon_visible(atom) {
        discard;
    }
    return cartoon_shade_opaque(input, front_facing, global_id);
}

// Full-visibility opaque fragment shader for reverse-order `closer_or_equal` draws.
// Callers must only bind this pipeline when every atom in the object is visible
// in cartoon. The far-plane guard preserves exact parity with a strict
// `closer` comparison against the cleared far-plane depth.
@fragment
fn fs_opaque_full_vis(
    input: VsOut,
    @builtin(front_facing) front_facing: bool,
) -> @location(0) vec4<f32> {
    if depth_is_background(input.clip_position.z) {
        discard;
    }
    let global_id = obj.atom_offset + input.group;
    return cartoon_shade_opaque(input, front_facing, global_id);
}

@fragment
fn fs_depth(input: VsOut) {
    let global_id = obj.atom_offset + input.group;
    if !scene_in_subset(global_id) { discard; }
    let atom = scene_atom(global_id);
    if !cartoon_visible(atom) {
        discard;
    }
    let base = cartoon_base_color(global_id);
    let alpha_mul = scene_atom_cartoon_alpha(atom, cartoon_params.alpha_mul);
    let alpha = base.a * alpha_mul;
    if alpha < 0.999 {
        discard;
    }
    return;
}
