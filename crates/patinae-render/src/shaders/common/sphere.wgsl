// The same proxy and analytic surface are used by color, depth and picking.
struct SphereInstance {
    @location(0) center: vec3<f32>,
    @location(1) radius: f32,
    @location(2) group_id: u32,
};

struct SphereVertex {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) @interpolate(flat) center_view: vec3<f32>,
    @location(1) offset: vec2<f32>,
    @location(2) @interpolate(flat) radius: f32,
    @location(3) @interpolate(flat) group_id: u32,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, instance: SphereInstance) -> SphereVertex {
    let id = vid % 6u;
    let corner = vec2<f32>(select(-1.0, 1.0, id == 1u || id == 4u || id == 5u),
                           select(-1.0, 1.0, id == 2u || id == 3u || id == 5u));
    let center = (frame.view * vec4<f32>(scene_position(instance.center), 1.0)).xyz;
    let offset = corner * sphere_extent(center, instance.radius);
    var out: SphereVertex;
    out.clip_position = frame.proj * vec4<f32>(center + vec3<f32>(offset, 0.0), 1.0);
    out.center_view = center;
    out.offset = offset;
    out.radius = instance.radius;
    out.group_id = instance.group_id;
    return out;
}

fn sphere_surface(input: SphereVertex) -> vec3<f32> {
    return sphere_local_hit(input.center_view, input.offset, input.radius, false);
}
