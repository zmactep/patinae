// Sphere impostor — billboard quad in view space + analytic ray-sphere FS.
// Fully opaque spheres write colour + depth; transparent spheres use WBOIT.
//
// `instance.group_id` carries the **object-local** atom index. The fragment
// shader prepends `obj.atom_offset` to fetch global SceneStore entries.
// Picking shader uses the local id directly so PackedId.atom_id is what
// the host expects.

// {{INCLUDE_FRAME}}
// {{INCLUDE_SCENE}}
// {{INCLUDE_WBOIT}}
// {{INCLUDE_LIGHTING}}

struct SphereParams {
    alpha_mul: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
};

@group(3) @binding(0) var<uniform> sphere_params: SphereParams;

// {{INCLUDE_SPHERE_IMPOSTOR}}

struct OpaqueOut {
    @builtin(frag_depth) depth: f32,
    @location(0)         color: vec4<f32>,
};

struct SphereDepthOut {
    @builtin(frag_depth) depth: f32,
};

struct SphereShade {
    clip_z:  f32,
    lit:     vec3<f32>,
    alpha:   f32,
    z_view:  f32,
    world:   vec3<f32>,
};

fn shade_sphere(input: SphereVertex, global_id: u32) -> SphereShade {
    let normal = sphere_surface(input);
    let hit = input.center_view + normal;
    let base = scene_sphere_color(global_id);
    let view_dir = view_direction(hit);
    var lit = classic_lighting(normal, view_dir, base.rgb);
    lit = apply_fog(lit, -hit.z);
    lit = apply_depth_cue(lit, -hit.z);

    let clip_z = sphere_depth(hit);

    let atom = scene_atom(global_id);
    let alpha_mul = scene_atom_sphere_alpha(atom, sphere_params.alpha_mul);

    var out: SphereShade;
    out.clip_z = clip_z;
    out.lit    = lit;
    out.alpha  = base.a * alpha_mul;
    out.z_view = -hit.z;
    out.world  = (frame.view_inv * vec4<f32>(hit, 1.0)).xyz;
    return out;
}

struct SphereTranslucentOut {
    @location(0) accum: vec4<f32>,
    @location(1) reveal: f32,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_main(input: SphereVertex) -> SphereTranslucentOut {
    let global_id = obj.atom_offset + input.group_id;
    if !scene_visible(global_id) {
        discard;
    }
    let s = shade_sphere(input, global_id);
    let lit = apply_shadow(s.lit, s.world);
    let wboit = write_translucent(lit, s.alpha, s.z_view, frame.clip.w);
    return SphereTranslucentOut(wboit.accum, wboit.reveal, s.clip_z);
}

@fragment
fn fs_opaque(input: SphereVertex) -> OpaqueOut {
    let global_id = obj.atom_offset + input.group_id;
    if !scene_visible(global_id) {
        discard;
    }
    let s = shade_sphere(input, global_id);
    var out: OpaqueOut;
    out.depth = s.clip_z;
    out.color = vec4<f32>(apply_shadow(s.lit, s.world), 1.0);
    return out;
}

@fragment
fn fs_depth(input: SphereVertex) -> SphereDepthOut {
    let global_id = obj.atom_offset + input.group_id;
    if !scene_visible(global_id) {
        discard;
    }
    let base = scene_sphere_color(global_id);
    let atom = scene_atom(global_id);
    let alpha_mul = scene_atom_sphere_alpha(atom, sphere_params.alpha_mul);
    let alpha = base.a * alpha_mul;
    if alpha < 0.999 { discard; }

    let hit = input.center_view + sphere_surface(input);
    return SphereDepthOut(sphere_depth(hit));
}
