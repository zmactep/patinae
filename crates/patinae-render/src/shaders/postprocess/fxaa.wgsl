// Directional FXAA on premultiplied scene color and coverage.

@group(0) @binding(0) var src_color: texture_2d<f32>;

const EDGE_MIN: f32 = 0.0312;
const EDGE_RELATIVE: f32 = 0.125;
// Maximum span search in each direction, in texels.
const SEARCH_RADIUS: i32 = 14;

fn rgb2luma(rgb: vec3<f32>) -> f32 {
    return sqrt(dot(rgb, vec3<f32>(0.299, 0.587, 0.114)));
}

fn signal(color: vec4<f32>, use_coverage: bool) -> f32 {
    return select(rgb2luma(color.rgb), color.a, use_coverage);
}

fn signal_range(center: f32, neighbors: vec4<f32>) -> f32 {
    let low = min(center, min(min(neighbors.x, neighbors.y), min(neighbors.z, neighbors.w)));
    let high = max(center, max(max(neighbors.x, neighbors.y), max(neighbors.z, neighbors.w)));
    return high - low;
}

// A zero delta denotes an unfinished span. Its distance is only a lower bound.
struct SpanEnd {
    distance: f32,
    delta: f32,
};

fn find_end(p: vec2<i32>, across: vec2<i32>, along: vec2<i32>, available: i32,
            midpoint: f32, threshold: f32, use_coverage: bool) -> SpanEnd {
    let limit = min(SEARCH_RADIUS, available);
    for (var distance = 1; distance <= limit; distance++) {
        let offset = along * distance;
        let a = signal(textureLoad(src_color, p + offset, 0), use_coverage);
        let b = signal(textureLoad(src_color, across + offset, 0), use_coverage);
        let delta = 0.5 * (a + b) - midpoint;
        if (abs(delta) >= threshold) {
            // The transition lies between the last matching and first differing pair.
            return SpanEnd(f32(distance) - 0.5, delta);
        }
    }
    return SpanEnd(f32(limit) + 0.5, 0.0);
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let p = vec2<i32>(pos.xy);
    let last = vec2<i32>(textureDimensions(src_color)) - 1;
    let lo = max(p - 1, vec2<i32>(0));
    let hi = min(p + 1, last);
    let center = textureLoad(src_color, p, 0);
    let north = textureLoad(src_color, vec2<i32>(p.x, lo.y), 0);
    let south = textureLoad(src_color, vec2<i32>(p.x, hi.y), 0);
    let west = textureLoad(src_color, vec2<i32>(lo.x, p.y), 0);
    let east = textureLoad(src_color, vec2<i32>(hi.x, p.y), 0);
    let luma = vec4<f32>(rgb2luma(north.rgb), rgb2luma(south.rgb), rgb2luma(west.rgb), rgb2luma(east.rgb));
    let coverage = vec4<f32>(north.a, south.a, west.a, east.a);
    let center_luma = rgb2luma(center.rgb);
    let use_coverage = signal_range(center.a, coverage) > signal_range(center_luma, luma);
    let c = select(center_luma, center.a, use_coverage);
    let s = select(luma, coverage, use_coverage);
    let peak = max(c, max(max(s.x, s.y), max(s.z, s.w)));
    if (signal_range(c, s) < max(EDGE_MIN, peak * EDGE_RELATIVE)) {
        return center;
    }

    let nw = signal(textureLoad(src_color, lo, 0), use_coverage);
    let ne = signal(textureLoad(src_color, vec2<i32>(hi.x, lo.y), 0), use_coverage);
    let sw = signal(textureLoad(src_color, vec2<i32>(lo.x, hi.y), 0), use_coverage);
    let se = signal(textureLoad(src_color, hi, 0), use_coverage);
    // Compare the second differences across three adjacent columns and rows.
    let horizontal = abs(nw + sw - 2.0 * s.z) + 2.0 * abs(s.x + s.y - 2.0 * c) + abs(ne + se - 2.0 * s.w);
    let vertical = abs(nw + ne - 2.0 * s.x) + 2.0 * abs(s.z + s.w - 2.0 * c) + abs(sw + se - 2.0 * s.y);
    let along_x = horizontal >= vertical;
    let along = select(vec2<i32>(0, 1), vec2<i32>(1, 0), along_x);
    let sides = select(s.zw, s.xy, along_x);
    let positive = abs(sides.y - c) > abs(sides.x - c);
    let neighbor = select(select(west, east, positive), select(north, south, positive), along_x);
    let gradient = select(sides.x, sides.y, positive) - c;
    if (gradient == 0.0) { return center; }

    let across = clamp(p + along.yx * select(-1, 1, positive), vec2<i32>(0), last);
    let midpoint = c + 0.5 * gradient;
    let threshold = 0.25 * abs(gradient);
    let backward = find_end(p, across, -along, select(p.y, p.x, along_x), midpoint, threshold, use_coverage);
    let forward = find_end(p, across, along, select(last.y - p.y, last.x - p.x, along_x), midpoint, threshold, use_coverage);
    let span = backward.distance + forward.distance;
    // At the midpoint of a slanted step the ramp crosses the texel center.
    // Its positive half covers a triangle of width 1/2 and height 1/(2*span).
    if (backward.distance == forward.distance && backward.delta * forward.delta < 0.0) {
        return mix(center, neighbor, 0.125 / span);
    }
    let nearest_delta = select(forward.delta, backward.delta, backward.distance < forward.distance);
    // Only the side opposite the nearer endpoint needs fractional coverage.
    if (nearest_delta * gradient <= 0.0) { return center; }
    let offset = 0.5 - min(backward.distance, forward.distance) / span;
    return mix(center, neighbor, offset);
}
