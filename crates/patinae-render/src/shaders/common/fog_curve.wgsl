// Positive view-space depth. The pivot maps to 0.5 and distant geometry
// approaches the background smoothly, even when the clip slab changes.
fn fog_blend(color: vec3<f32>, depth: f32, fog: vec4<f32>, tint: vec3<f32>) -> vec3<f32> {
    if fog.z <= 0.0 || fog.w >= 1.0 || fog.y <= 0.0 {
        return color;
    }
    let offset = depth - fog.x;
    let q = 0.5 + 0.5 * offset / (fog.y + abs(offset));
    let t = fog.z * smoothstep(fog.w, 1.0, q);
    return mix(color, tint, t);
}
