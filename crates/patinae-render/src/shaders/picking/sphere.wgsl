// Sphere picking — same impostor + ray-sphere as the colour shader, writes
// `PackedId(rep_kind=Sphere, object_id, atom_id=group_id)` into Rg32Uint.

// {{INCLUDE_FRAME}}
// {{INCLUDE_PICKING}}
// {{INCLUDE_PICKING_SCENE}}

@group(2) @binding(0) var<uniform> picking: PickingParams;

// {{INCLUDE_SPHERE_IMPOSTOR}}

struct PickOut {
    @location(0) id:    vec2<u32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn fs_main(input: SphereVertex) -> PickOut {
    let global_id = obj.atom_offset + input.group_id;
    if !scene_visible(global_id) {
        discard;
    }

    let hit = input.center_view + sphere_surface(input);
    return PickOut(pack_id(picking.rep_object, input.group_id), sphere_depth(hit));
}
