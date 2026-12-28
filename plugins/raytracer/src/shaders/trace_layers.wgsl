struct Ray {
    origin: vec3<f32>,
    direction: vec3<f32>,
}

fn generate_ray(pixel: vec2<f32>) -> Ray {
    let ndc = vec2<f32>(
        (pixel.x + 0.5) / uniforms.viewport.x * 2.0 - 1.0,
        1.0 - (pixel.y + 0.5) / uniforms.viewport.y * 2.0
    );
    // The diagonal scales map view XY to NDC at unit clip w. This is
    // the plane z = -1 in perspective and every plane in orthography.
    let half_height = 1.0 / uniforms.proj_matrix[1][1];
    let aspect = uniforms.proj_matrix[1][1] / uniforms.proj_matrix[0][0];
    let offset = vec2<f32>(ndc.x * aspect * half_height, ndc.y * half_height);
    let perspective = uniforms.proj_matrix[3][3] == 0.0;
    let origin = select(offset, vec2<f32>(0.0), perspective);
    let direction = select(vec2<f32>(0.0), offset, perspective);
    let world_origin = uniforms.view_inv_matrix * vec4<f32>(origin, 0.0, 1.0);
    let world_direction = uniforms.view_inv_matrix * vec4<f32>(normalize(vec3<f32>(direction, -1.0)), 0.0);
    return Ray(world_origin.xyz, normalize(world_direction.xyz));
}

struct RaySample {
    color: vec4<f32>,
    depth: f32,
    normal: vec3<f32>,
}

fn trace_layers(primary: Ray) -> RaySample {
    var current_ray = primary;
    var final_color = vec3<f32>(0.0, 0.0, 0.0);
    var accumulated_alpha = 0.0;
    var depth: f32 = 1.0;
    var normal = vec3<f32>(0.5, 0.5, 1.0);
    var first_hit = true;

    // Determine background behavior
    let use_transparent_bg = uniforms.ray_opaque_background == 0u;

    // Transparency mode handling:
    // Mode 0: fast/ugly - treat everything as opaque, single pass
    // Mode 1: multi-layer - trace through and composite all transparent layers
    // Mode 2: uni-layer - only first transparent layer contributes, then find what's behind

    var max_passes = max(uniforms.ray_max_passes, 1u);
    if uniforms.transparency_mode == 2u {
        max_passes = max(max_passes, 2u);
    }
    var opaque_only_trace = false;

    for (var layer_idx = 0u; layer_idx < max_passes; layer_idx++) {
        let hit = trace_ray(current_ray, opaque_only_trace);

        if !hit.hit {
            break;
        }

        // Each continuation starts at a surface. Its local hit.t no longer
        // measures distance from the camera, even for the central ray.
        let hit_point = current_ray.origin + hit.t * current_ray.direction;
        let hit_view = uniforms.view_matrix * vec4<f32>(hit_point, 1.0);
        if first_hit {
            // Only the first surface supplies depth and normals for outlines.
            let hit_clip = uniforms.proj_matrix * hit_view;
            depth = clamp(hit_clip.z / hit_clip.w, 0.001, 0.998);
            normal = hit.normal * 0.5 + 0.5;
            first_hit = false;
        }

        var hit_color = shade(current_ray, hit);
        if uniforms.ray_trace_fog != 0u {
            hit_color = fog_blend(hit_color, -hit_view.z, uniforms.fog, uniforms.fog_color.rgb);
        }

        // Mode 0 treats the first surface as opaque. Other modes composite
        // front to back, so fog affects each layer's RGB but never its alpha.
        let layer_alpha = select(1.0 - hit.transparency, 1.0, uniforms.transparency_mode == 0u);
        let contribution = (1.0 - accumulated_alpha) * layer_alpha;
        final_color += hit_color * contribution;
        accumulated_alpha += contribution;
        if accumulated_alpha > 0.999 {
            accumulated_alpha = 1.0;
            break;
        }
        if uniforms.transparency_mode == 0u || hit.transparency <= 0.001 {
            break;
        }

        if uniforms.transparency_mode == 2u {
            opaque_only_trace = true;
        }

        // Continue ray from hit point (with small offset to avoid self-intersection)
        current_ray.origin = hit_point + current_ray.direction * EPSILON * 10.0;
        // Direction stays the same for transparency (no refraction)
    }

    if accumulated_alpha < 0.999 && !use_transparent_bg {
        final_color += uniforms.bg_color.rgb * (1.0 - accumulated_alpha);
        accumulated_alpha = 1.0;
    }
    let rgb = clamp(final_color, vec3<f32>(0.0), vec3<f32>(1.0));
    return RaySample(vec4<f32>(rgb, accumulated_alpha), depth, normal);
}
