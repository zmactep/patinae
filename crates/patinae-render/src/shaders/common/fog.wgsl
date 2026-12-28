fn apply_fog(color: vec3<f32>, depth: f32) -> vec3<f32> {
    return fog_blend(color, depth, frame.fog, frame.fog_color.rgb);
}

// Lines and dots only carry raster depth. Unproject its z and w components
// for both projection modes, including segments clipped by the hardware.
fn fog_view_depth(ndc_z: f32) -> f32 {
    let zw = frame.proj_inv[2].zw * ndc_z + frame.proj_inv[3].zw;
    return -zw.x / zw.y;
}
