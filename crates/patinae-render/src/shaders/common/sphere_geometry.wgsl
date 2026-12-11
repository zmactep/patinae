fn sphere_extent(center: vec3<f32>, radius: f32) -> vec2<f32> {
    if frame_perspective() {
        // Bound magnification using the nearest possible z on the sphere.
        let d = -center.z;
        let scale = (max(d, 0.0) + abs(center.xy)) / max(d - radius, 1e-6);
        return radius * min(scale, vec2<f32>(1.5));
    }
    return vec2<f32>(radius);
}

// Intersect from the billboard plane in sphere-local coordinates. Both terms
// in the discriminant stay on the scale of the radius at any camera distance.
fn sphere_local_hit(center: vec3<f32>, offset: vec2<f32>, radius: f32, show_interior: bool) -> vec3<f32> {
    let origin = vec3<f32>(offset, 0.0);
    var direction = vec3<f32>(0.0, 0.0, -1.0);
    if frame_perspective() {
        direction = normalize(center + origin);
    }
    let along = dot(offset, direction.xy);
    let half_chord_sq = (radius * radius - dot(offset, offset)) + along * along;
    if half_chord_sq < 0.0 { discard; }
    let half_chord = sqrt(half_chord_sq);
    let entry = origin - (along + half_chord) * direction;
    if show_interior && center.z + entry.z > -frame.clip.x {
        return origin + (half_chord - along) * direction;
    }
    return entry;
}

fn sphere_depth(hit: vec3<f32>) -> f32 {
    let clip = frame.proj * vec4<f32>(hit, 1.0);
    let depth = clip.z / clip.w;
    if clip.w <= 0.0 || depth < 0.0 || depth > 1.0 { discard; }
    return depth;
}
