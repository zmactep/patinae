// GPU compute shader for molecular raytracing
//
// This shader performs raytracing of molecular structures including:
// - Spheres (atoms)
// - Cylinders (line-like segments)
// - Capsules (sticks)
// - Triangles (surfaces, cartoons)
//
// Features:
// - BVH acceleration for efficient ray traversal
// - Shadows
// - Transparency with depth sorting
// - Fog/depth cue effects

// Uniform buffer
struct Uniforms {
    view_matrix: mat4x4<f32>,
    proj_matrix: mat4x4<f32>,
    view_inv_matrix: mat4x4<f32>,
    proj_inv_matrix: mat4x4<f32>,
    camera_pos: vec4<f32>,
    viewport: vec4<f32>,  // width, height, 1/width, 1/height
    // Multi-light support
    light_dirs: array<vec4<f32>, 9>, // Up to 9 directional lights
    light_count: i32,   // Number of active lights (1 = ambient only, 2+ = with positional)
    spec_count: i32,    // Number of lights contributing specular (-1 = all)
    _pad_light_0: i32,
    _pad_light_1: i32,
    // Lighting parameters
    ambient: f32,
    direct: f32,
    reflect: f32,
    specular: f32,
    shininess: f32,
    _pad_light1: f32,
    _pad_light2: f32,
    _pad_light3: f32,
    bg_color: vec4<f32>,
    fog: vec4<f32>,
    fog_color: vec4<f32>,
    sphere_count: u32,
    cylinder_count: u32,
    capsule_count: u32,
    triangle_count: u32,
    bvh_node_count: u32,
    _pad_count_0: u32,
    _pad_count_1: u32,
    _pad_count_2: u32,
    ray_shadow: u32,
    ray_max_passes: u32,
    ray_trace_fog: u32,
    ray_transparency_shadows: u32,
    // Ray trace mode settings
    ray_trace_mode: u32,        // 0=normal, 1=normal+outline, 2=outline only, 3=quantized+outline
    ray_opaque_background: u32, // 0=transparent, 1=opaque
    transparency_mode: u32,     // 0=fast/opaque, 1=multi-layer, 2=uni-layer
    _pad2: u32,
    ray_trace_color: vec4<f32>, // Color for outlines
}

struct PrimitiveMetadata {
    sphere_count: u32,
    cylinder_count: u32,
    capsule_count: u32,
    triangle_count: u32,
    primitive_count: u32,
    triangle_capacity: u32,
    visible_triangle_count: u32,
    overflow: u32,
}

// Sphere primitive
// Note: Using individual f32 for padding to match Rust struct layout
// (vec3<f32> has 16-byte alignment in WGSL which would cause layout mismatch)
struct Sphere {
    center: vec3<f32>,
    radius: f32,
    color: vec4<f32>,
    transparency: f32,
    _pad_a: f32, _pad_b: f32, _pad_c: f32,
}

// Cylinder primitive
struct Cylinder {
    start: vec3<f32>,
    radius: f32,
    end: vec3<f32>,
    _pad0: f32,
    color1: vec4<f32>,
    color2: vec4<f32>,
    transparency: f32,
    _pad_a: f32, _pad_b: f32, _pad_c: f32,
}

// Capsule primitive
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

// Triangle primitive
// {{INCLUDE_ARTIFACT_TRIANGLE}}

// BVH node
struct BvhNode {
    min: vec3<f32>,
    left_or_first: u32,
    max: vec3<f32>,
    count: u32,
}

// Hit information
struct HitInfo {
    t: f32,
    normal: vec3<f32>,
    color: vec4<f32>,
    transparency: f32,
    hit: bool,
}

// Bindings
@group(0) @binding(0) var<uniform> uniforms: Uniforms;
@group(0) @binding(1) var<storage, read> spheres: array<Sphere>;
@group(0) @binding(2) var<storage, read> cylinders: array<Cylinder>;
@group(0) @binding(3) var<storage, read> capsules: array<Capsule>;
@group(0) @binding(4) var<storage, read> triangles: array<Triangle>;
@group(0) @binding(5) var<storage, read> bvh_nodes: array<BvhNode>;
@group(0) @binding(6) var<storage, read> bvh_indices: array<u32>;
@group(0) @binding(7) var<storage, read_write> output_pixels: array<u32>;
@group(0) @binding(8) var<storage, read> metadata: PrimitiveMetadata;

// Constants
const EPSILON: f32 = 0.0001;
const MAX_T: f32 = 1e30;
const MAX_STACK_SIZE: u32 = 64u;

fn sign_extend_16(value: u32) -> i32 {
    let low = i32(value & 0xffffu);
    if low >= 32768 {
        return low - 65536;
    }
    return low;
}

fn oct_decode(packed: u32) -> vec3<f32> {
    var x = max(f32(sign_extend_16(packed)) / 32767.0, -1.0);
    var y = max(f32(sign_extend_16(packed >> 16u)) / 32767.0, -1.0);
    let z = 1.0 - abs(x) - abs(y);
    var out: vec3<f32>;
    if z < 0.0 {
        let ox = (1.0 - abs(y)) * select(-1.0, 1.0, x >= 0.0);
        let oy = (1.0 - abs(x)) * select(-1.0, 1.0, y >= 0.0);
        out = vec3<f32>(ox, oy, z);
    } else {
        out = vec3<f32>(x, y, z);
    }
    return normalize(out);
}

// Ray-sphere intersection
fn intersect_sphere(ray: Ray, sphere: Sphere) -> HitInfo {
    var hit: HitInfo;
    hit.hit = false;
    hit.t = MAX_T;

    let oc = ray.origin - sphere.center;
    let a = dot(ray.direction, ray.direction);
    let b = 2.0 * dot(oc, ray.direction);
    let c = dot(oc, oc) - sphere.radius * sphere.radius;
    let discriminant = b * b - 4.0 * a * c;

    if discriminant < 0.0 {
        return hit;
    }

    let sqrt_d = sqrt(discriminant);
    var t = (-b - sqrt_d) / (2.0 * a);

    if t < EPSILON {
        t = (-b + sqrt_d) / (2.0 * a);
    }

    if t < EPSILON {
        return hit;
    }

    hit.hit = true;
    hit.t = t;
    let hit_point = ray.origin + t * ray.direction;
    hit.normal = normalize(hit_point - sphere.center);
    hit.color = sphere.color;
    hit.transparency = sphere.transparency;

    return hit;
}

// Ray-cylinder intersection
fn intersect_cylinder(ray: Ray, cyl: Cylinder) -> HitInfo {
    var hit: HitInfo;
    hit.hit = false;
    hit.t = MAX_T;

    let axis = cyl.end - cyl.start;
    let axis_len = length(axis);
    if axis_len < EPSILON {
        return hit;
    }
    let axis_norm = axis / axis_len;

    // Transform ray to cylinder-local space
    let oc = ray.origin - cyl.start;
    let d_perp = ray.direction - dot(ray.direction, axis_norm) * axis_norm;
    let o_perp = oc - dot(oc, axis_norm) * axis_norm;

    let a = dot(d_perp, d_perp);
    let b = 2.0 * dot(o_perp, d_perp);
    let c = dot(o_perp, o_perp) - cyl.radius * cyl.radius;

    let discriminant = b * b - 4.0 * a * c;

    if discriminant < 0.0 {
        return hit;
    }

    let sqrt_d = sqrt(discriminant);
    var t = (-b - sqrt_d) / (2.0 * a);

    if t < EPSILON {
        t = (-b + sqrt_d) / (2.0 * a);
    }

    if t < EPSILON {
        return hit;
    }

    // Check if hit is within cylinder bounds
    let hit_point = ray.origin + t * ray.direction;
    let height = dot(hit_point - cyl.start, axis_norm);

    if height < 0.0 || height > axis_len {
        return hit;
    }

    hit.hit = true;
    hit.t = t;

    // Calculate normal (perpendicular to axis)
    let closest_on_axis = cyl.start + height * axis_norm;
    hit.normal = normalize(hit_point - closest_on_axis);

    // Interpolate color based on position along cylinder
    let t_along = height / axis_len;
    hit.color = mix(cyl.color1, cyl.color2, t_along);
    hit.transparency = cyl.transparency;

    return hit;
}

fn intersect_capsule_cap(
    ray: Ray,
    center: vec3<f32>,
    radius: f32,
    color: vec4<f32>,
    transparency: f32,
) -> HitInfo {
    var hit: HitInfo;
    hit.hit = false;
    hit.t = MAX_T;

    let oc = ray.origin - center;
    let a = dot(ray.direction, ray.direction);
    let b = 2.0 * dot(oc, ray.direction);
    let c = dot(oc, oc) - radius * radius;
    let discriminant = b * b - 4.0 * a * c;
    if discriminant < 0.0 {
        return hit;
    }

    let sqrt_d = sqrt(discriminant);
    var t = (-b - sqrt_d) / (2.0 * a);
    if t < EPSILON {
        t = (-b + sqrt_d) / (2.0 * a);
    }
    if t < EPSILON {
        return hit;
    }

    hit.hit = true;
    hit.t = t;
    let hit_point = ray.origin + t * ray.direction;
    hit.normal = normalize(hit_point - center);
    hit.color = color;
    hit.transparency = transparency;
    return hit;
}

// Ray-capsule intersection
fn intersect_capsule(ray: Ray, capsule: Capsule) -> HitInfo {
    var closest: HitInfo;
    closest.hit = false;
    closest.t = MAX_T;

    let axis = capsule.end - capsule.start;
    let axis_len = length(axis);
    if capsule.radius <= 0.0 || capsule.transparency >= 1.0 || axis_len < EPSILON {
        return closest;
    }
    let axis_norm = axis / axis_len;

    let oc = ray.origin - capsule.start;
    let d_perp = ray.direction - dot(ray.direction, axis_norm) * axis_norm;
    let o_perp = oc - dot(oc, axis_norm) * axis_norm;

    let a = dot(d_perp, d_perp);
    let b = 2.0 * dot(o_perp, d_perp);
    let c = dot(o_perp, o_perp) - capsule.radius * capsule.radius;
    let discriminant = b * b - 4.0 * a * c;

    if a > EPSILON && discriminant >= 0.0 {
        let sqrt_d = sqrt(discriminant);
        var t = (-b - sqrt_d) / (2.0 * a);
        if t < EPSILON {
            t = (-b + sqrt_d) / (2.0 * a);
        }
        if t >= EPSILON {
            let hit_point = ray.origin + t * ray.direction;
            let height = dot(hit_point - capsule.start, axis_norm);
            if height >= 0.0 && height <= axis_len {
                closest.hit = true;
                closest.t = t;
                let closest_on_axis = capsule.start + height * axis_norm;
                closest.normal = normalize(hit_point - closest_on_axis);
                let t_along = height / axis_len;
                closest.color = mix(capsule.color1, capsule.color2, t_along);
                closest.transparency = capsule.transparency;
            }
        }
    }

    let cap_start = intersect_capsule_cap(
        ray,
        capsule.start,
        capsule.radius,
        capsule.color1,
        capsule.transparency,
    );
    if cap_start.hit && cap_start.t < closest.t {
        closest = cap_start;
    }

    let cap_end = intersect_capsule_cap(
        ray,
        capsule.end,
        capsule.radius,
        capsule.color2,
        capsule.transparency,
    );
    if cap_end.hit && cap_end.t < closest.t {
        closest = cap_end;
    }

    return closest;
}

// Ray-triangle intersection (Möller-Trumbore)
fn intersect_triangle(ray: Ray, tri: Triangle) -> HitInfo {
    var hit: HitInfo;
    hit.hit = false;
    hit.t = MAX_T;

    let v0 = tri.v0.xyz;
    let v1 = tri.v1.xyz;
    let v2 = tri.v2.xyz;
    let e1 = v1 - v0;
    let e2 = v2 - v0;
    let h = cross(ray.direction, e2);
    let a = dot(e1, h);

    if abs(a) < EPSILON {
        return hit;
    }

    let f = 1.0 / a;
    let s = ray.origin - v0;
    let u = f * dot(s, h);

    if u < 0.0 || u > 1.0 {
        return hit;
    }

    let q = cross(s, e1);
    let v = f * dot(ray.direction, q);

    if v < 0.0 || u + v > 1.0 {
        return hit;
    }

    let t = f * dot(e2, q);

    if t < EPSILON {
        return hit;
    }

    hit.hit = true;
    hit.t = t;

    // Interpolate normal
    let w = 1.0 - u - v;
    let n0 = oct_decode(tri.normal_oct.x);
    let n1 = oct_decode(tri.normal_oct.y);
    let n2 = oct_decode(tri.normal_oct.z);
    hit.normal = normalize(w * n0 + u * n1 + v * n2);
    hit.color = tri.color;
    hit.transparency = 1.0 - tri.color.a;

    return hit;
}

// Ray-AABB intersection
fn intersect_aabb(ray: Ray, box_min: vec3<f32>, box_max: vec3<f32>) -> bool {
    let inv_dir = 1.0 / ray.direction;

    let t1 = (box_min - ray.origin) * inv_dir;
    let t2 = (box_max - ray.origin) * inv_dir;

    let tmin_v = min(t1, t2);
    let tmax_v = max(t1, t2);

    let tmin = max(max(tmin_v.x, tmin_v.y), tmin_v.z);
    let tmax = min(min(tmax_v.x, tmax_v.y), tmax_v.z);

    return tmax >= max(tmin, 0.0);
}

// Decode primitive index
fn decode_index(encoded: u32) -> vec2<u32> {
    let prim_type = encoded >> 30u;
    let index = encoded & 0x3FFFFFFFu;
    return vec2<u32>(prim_type, index);
}

// Trace ray through BVH
fn trace_ray(ray: Ray, opaque_only: bool) -> HitInfo {
    var closest: HitInfo;
    closest.hit = false;
    closest.t = MAX_T;

    // If no BVH nodes, do brute force
    if arrayLength(&bvh_nodes) == 0u {
        // Brute force spheres
        for (var i = 0u; i < metadata.sphere_count; i++) {
            let hit = intersect_sphere(ray, spheres[i]);
            if hit.hit && (!opaque_only || hit.transparency <= 0.001) && hit.t < closest.t {
                closest = hit;
            }
        }
        // Brute force cylinders
        for (var i = 0u; i < metadata.cylinder_count; i++) {
            let hit = intersect_cylinder(ray, cylinders[i]);
            if hit.hit && (!opaque_only || hit.transparency <= 0.001) && hit.t < closest.t {
                closest = hit;
            }
        }
        // Brute force capsules
        for (var i = 0u; i < metadata.capsule_count; i++) {
            let hit = intersect_capsule(ray, capsules[i]);
            if hit.hit && (!opaque_only || hit.transparency <= 0.001) && hit.t < closest.t {
                closest = hit;
            }
        }
        // Brute force triangles
        for (var i = 0u; i < metadata.triangle_count; i++) {
            let hit = intersect_triangle(ray, triangles[i]);
            if hit.hit && (!opaque_only || hit.transparency <= 0.001) && hit.t < closest.t {
                closest = hit;
            }
        }
        return closest;
    }

    // BVH traversal with stack
    var stack: array<u32, 64>;
    var stack_ptr = 0u;
    stack[stack_ptr] = 0u;
    stack_ptr++;

    while stack_ptr > 0u {
        stack_ptr--;
        let node_idx = stack[stack_ptr];
        let node = bvh_nodes[node_idx];
        if node.left_or_first == 0xffffffffu && node.count == 0u {
            continue;
        }

        // Test AABB
        if !intersect_aabb(ray, node.min, node.max) {
            continue;
        }

        if node.count > 0u {
            // Leaf node - test primitives
            let first = node.left_or_first;
            let count = node.count;

            for (var i = 0u; i < count; i++) {
                let encoded = bvh_indices[first + i];
                let decoded = decode_index(encoded);
                let prim_type = decoded.x;
                let prim_idx = decoded.y;

                var hit: HitInfo;
                hit.hit = false;

                if prim_type == 0u && prim_idx < metadata.sphere_count {
                    hit = intersect_sphere(ray, spheres[prim_idx]);
                } else if prim_type == 1u && prim_idx < metadata.cylinder_count {
                    hit = intersect_cylinder(ray, cylinders[prim_idx]);
                } else if prim_type == 2u && prim_idx < metadata.triangle_count {
                    hit = intersect_triangle(ray, triangles[prim_idx]);
                } else if prim_type == 3u && prim_idx < metadata.capsule_count {
                    hit = intersect_capsule(ray, capsules[prim_idx]);
                }

                if hit.hit && (!opaque_only || hit.transparency <= 0.001) && hit.t < closest.t {
                    closest = hit;
                }
            }
        } else {
            // Internal node - push children
            let left = node.left_or_first;
            let right = left + 1u;

            if stack_ptr < MAX_STACK_SIZE - 1u {
                stack[stack_ptr] = left;
                stack_ptr++;
                stack[stack_ptr] = right;
                stack_ptr++;
            }
        }
    }

    return closest;
}

// Check shadow ray using BVH acceleration
fn trace_shadow(ray: Ray, max_t: f32) -> bool {
    // If no BVH nodes, do brute force (fallback for small scenes)
    if arrayLength(&bvh_nodes) == 0u {
        for (var i = 0u; i < metadata.sphere_count; i++) {
            let hit = intersect_sphere(ray, spheres[i]);
            if hit.hit && hit.t > EPSILON && hit.t < max_t && hit.transparency < 0.5 {
                return true;
            }
        }
        for (var i = 0u; i < metadata.cylinder_count; i++) {
            let hit = intersect_cylinder(ray, cylinders[i]);
            if hit.hit && hit.t > EPSILON && hit.t < max_t && hit.transparency < 0.5 {
                return true;
            }
        }
        for (var i = 0u; i < metadata.capsule_count; i++) {
            let hit = intersect_capsule(ray, capsules[i]);
            if hit.hit && hit.t > EPSILON && hit.t < max_t && hit.transparency < 0.5 {
                return true;
            }
        }
        for (var i = 0u; i < metadata.triangle_count; i++) {
            let hit = intersect_triangle(ray, triangles[i]);
            if hit.hit && hit.t > EPSILON && hit.t < max_t && hit.transparency < 0.5 {
                return true;
            }
        }
        return false;
    }

    // BVH traversal - early exit on any hit
    var stack: array<u32, 64>;
    var stack_ptr = 0u;
    stack[stack_ptr] = 0u;
    stack_ptr++;

    while stack_ptr > 0u {
        stack_ptr--;
        let node_idx = stack[stack_ptr];
        let node = bvh_nodes[node_idx];
        if node.left_or_first == 0xffffffffu && node.count == 0u {
            continue;
        }

        // Test AABB
        if !intersect_aabb(ray, node.min, node.max) {
            continue;
        }

        if node.count > 0u {
            // Leaf node - test primitives
            let first = node.left_or_first;
            let count = node.count;

            for (var i = 0u; i < count; i++) {
                let encoded = bvh_indices[first + i];
                let decoded = decode_index(encoded);
                let prim_type = decoded.x;
                let prim_idx = decoded.y;

                var hit: HitInfo;
                hit.hit = false;

                if prim_type == 0u && prim_idx < metadata.sphere_count {
                    hit = intersect_sphere(ray, spheres[prim_idx]);
                } else if prim_type == 1u && prim_idx < metadata.cylinder_count {
                    hit = intersect_cylinder(ray, cylinders[prim_idx]);
                } else if prim_type == 2u && prim_idx < metadata.triangle_count {
                    hit = intersect_triangle(ray, triangles[prim_idx]);
                } else if prim_type == 3u && prim_idx < metadata.capsule_count {
                    hit = intersect_capsule(ray, capsules[prim_idx]);
                }

                // Early exit on any valid shadow hit
                if hit.hit && hit.t > EPSILON && hit.t < max_t && hit.transparency < 0.5 {
                    return true;
                }
            }
        } else {
            // Internal node - push children
            let left = node.left_or_first;
            let right = left + 1u;

            if stack_ptr < MAX_STACK_SIZE - 1u {
                stack[stack_ptr] = left;
                stack_ptr++;
                stack[stack_ptr] = right;
                stack_ptr++;
            }
        }
    }

    return false;
}

fn should_cast_shadow_for_hit(hit: HitInfo) -> bool {
    return uniforms.ray_shadow != 0u &&
        (hit.transparency <= 0.001 || uniforms.ray_transparency_shadows != 0u);
}

// Shade a hit point with the classic multi-light model.
// - Headlight (camera direction): Always active with 'direct' intensity, CASTS SHADOWS
// - Positional lights (light, light2-light9): Use 'reflect' intensity, first casts shadows
// - light_count controls number of positional lights (1 = none, 2+ = positional lights)
// - spec_count controls how many lights contribute specular (-1 = all)
fn shade(ray: Ray, hit: HitInfo) -> vec3<f32> {
    let hit_point = ray.origin + hit.t * ray.direction;
    let normal = hit.normal;
    let view_dir = normalize(-ray.direction);

    // Ensure normal faces the viewer
    var n = normal;
    if dot(n, view_dir) < 0.0 {
        n = -n;
    }

    // === FLAT LIGHTING for mode 3 with light_count = 1 ===
    // light_count = 1 means ambient-only output with no directional lights.
    // For mode 3 (quantized), this produces clean single-color surfaces
    if uniforms.ray_trace_mode == 3u && uniforms.light_count == 1 {
        // Use boosted ambient (direct is already added to ambient on CPU when light_count < 2)
        let flat_brightness = uniforms.ambient + uniforms.direct;
        return hit.color.rgb * min(flat_brightness, 1.0);
    }

    // Shadow bias for all shadow rays
    let shadow_bias = max(hit.t * 0.0005, 0.05);
    let cast_shadows = should_cast_shadow_for_hit(hit);

    // === AMBIENT ===
    var color = hit.color.rgb * uniforms.ambient;

    // === HEADLIGHT (camera direction, always active) ===
    // Light comes from camera direction - ensures front-facing surfaces are always lit
    let headlight_ndotl = max(dot(n, view_dir), 0.0);

    // Headlight shadow (trace toward viewer/camera)
    var headlight_shadow = 1.0;
    if cast_shadows && headlight_ndotl > 0.001 {
        let shadow_origin = hit_point + n * shadow_bias;
        let shadow_ray = Ray(shadow_origin, view_dir);
        if trace_shadow(shadow_ray, MAX_T) {
            headlight_shadow = 0.0;
        }
    }

    // Headlight diffuse with shadow
    color += hit.color.rgb * headlight_ndotl * uniforms.direct * headlight_shadow;

    // Headlight specular (Blinn-Phong) - view and light are same direction
    if uniforms.specular > 0.0 && headlight_shadow > 0.5 && headlight_ndotl > 0.0 {
        // For headlight, H = normalize(L + V) where L = V, so H = V
        let spec = pow(headlight_ndotl, uniforms.shininess);
        let spec_intensity = 0.5;  // specular_intensity default
        color += vec3<f32>(1.0) * spec * uniforms.specular * spec_intensity;
    }

    // === POSITIONAL LIGHTS (when light_count >= 2) ===
    // light_count = 1: headlight only (no positional lights)
    // light_count = 2: headlight + 1 positional light
    // light_count = N: headlight + N-1 positional lights
    let num_pos_lights = max(uniforms.light_count - 1, 0);

    // Resolve spec_count: -1 means all lights contribute specular
    let effective_spec_count = select(uniforms.spec_count, num_pos_lights + 1, uniforms.spec_count < 0);

    for (var i = 0; i < num_pos_lights; i++) {
        // Light directions are in view space. Transform them into world
        // space because raytracing works in world space. The setting stores
        // direction from light to scene, so negate it for surface-to-light.
        let light_view = -uniforms.light_dirs[i].xyz;
        let light_dir = normalize((uniforms.view_inv_matrix * vec4<f32>(light_view, 0.0)).xyz);

        let ndotl = max(dot(n, light_dir), 0.0);

        // First positional light casts shadows
        var shadow = 1.0;
        if i == 0 && cast_shadows && ndotl > 0.001 {
            let shadow_origin = hit_point + n * shadow_bias;
            let shadow_ray = Ray(shadow_origin, light_dir);
            if trace_shadow(shadow_ray, MAX_T) {
                shadow = 0.0;
            }
        }

        // Positional lights use 'reflect' intensity
        color += hit.color.rgb * ndotl * uniforms.reflect * shadow;

        // Specular contribution from positional lights - only if within spec_count
        // (i + 1) because headlight is index 0
        if uniforms.specular > 0.0 && ndotl > 0.0 && shadow > 0.5 && (i + 1) < effective_spec_count {
            let h = normalize(light_dir + view_dir);
            let spec = pow(max(dot(n, h), 0.0), uniforms.shininess);
            let spec_intensity = 0.5 * 0.3;  // Weaker specular for positional lights
            color += vec3<f32>(1.0) * spec * uniforms.specular * spec_intensity;
        }
    }

    return color;
}

@compute @workgroup_size(8, 8, 1)
fn main(@builtin(global_invocation_id) global_id: vec3<u32>) {
    let pixel = vec2<f32>(f32(global_id.x), f32(global_id.y));

    // Bounds check
    if pixel.x >= uniforms.viewport.x || pixel.y >= uniforms.viewport.y {
        return;
    }

    let result = trace_layers(generate_ray(pixel));
    let output_index = global_id.y * u32(uniforms.viewport.x) + global_id.x;
    output_pixels[output_index] = pack4x8unorm(result.color);
}
