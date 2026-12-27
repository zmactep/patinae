struct ConvertParams {
    instance_capacity: u32,
    output_offset: u32,
    atom_offset: u32,
    rep_slot: u32,
    transparency: f32,
    line_radius: f32,
    dispatch_width: u32,
    _pad0: u32,
}

@group(0) @binding(1) var<storage, read> color_lut: array<ColorLutEntry>;
@group(0) @binding(2) var<storage, read> draw_args: array<u32>;
@group(0) @binding(4) var<uniform> params: ConvertParams;

fn material_for_group(group_id: u32) -> vec4<f32> {
    let entry = color_lut[params.atom_offset + group_id];
    let packed = rep_packed_color(entry.reps, params.rep_slot);
    var rgba = select(unpack_rep_rgb8(packed), entry.base, packed == REP_COLOR_INHERIT);
    rgba.a = clamp(rgba.a * (1.0 - params.transparency), 0.0, 1.0);
    return rgba;
}
