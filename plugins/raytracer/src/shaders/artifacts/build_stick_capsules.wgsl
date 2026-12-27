struct StickInstance {
    p0_radius: vec4<f32>,
    p1_pad: vec4<f32>,
    groups: vec2<u32>,
    _pad: vec2<u32>,
}

struct Capsule {
    start: vec3<f32>,
    radius: f32,
    end: vec3<f32>,
    _pad0: f32,
    color1: vec4<f32>,
    color2: vec4<f32>,
    transparency: f32,
    _pad_a: f32, _pad_b: f32, _pad_c: f32,
}

// {{INCLUDE_ARTIFACT_COLOR}}
// {{INCLUDE_ARTIFACT_INSTANCE}}

@group(0) @binding(0) var<storage, read> instances: array<StickInstance>;
@group(0) @binding(3) var<storage, read_write> capsules: array<Capsule>;

fn invalid_capsule() -> Capsule {
    return Capsule(vec3<f32>(0.0), 0.0, vec3<f32>(0.0), 0.0, vec4<f32>(0.0), vec4<f32>(0.0), 1.0, 0.0, 0.0, 0.0);
}

@compute @workgroup_size(128)
fn build_capsules(@builtin(global_invocation_id) gid: vec3<u32>) {
    let instance_index = gid.y * params.dispatch_width + gid.x;
    if instance_index >= params.instance_capacity {
        return;
    }
    let out_index = params.output_offset + instance_index;
    if instance_index >= draw_args[1] {
        capsules[out_index] = invalid_capsule();
        return;
    }

    let inst = instances[instance_index];
    let color1 = material_for_group(inst.groups.x);
    let color2 = material_for_group(inst.groups.y);
    capsules[out_index] = Capsule(
        inst.p0_radius.xyz,
        inst.p0_radius.w,
        inst.p1_pad.xyz,
        0.0,
        color1,
        color2,
        1.0 - min(color1.a, color2.a),
        0.0, 0.0, 0.0,
    );
}
