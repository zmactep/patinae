// SMAA 1x High, adapted from iryoku/smaa, 71c806a838bdd7d517df19192a20f0c61b3ca29d.
// Copyright (C) 2013 Jorge Jimenez, Jose I. Echevarria, Belen Masia,
// Fernando Navarro and Diego Gutierrez.

@group(0) @binding(0) var source: texture_2d<f32>; // premultiplied scene
@group(0) @binding(1) var linear_clamp: sampler;
@group(0) @binding(2) var edges: texture_2d<f32>; // R west, G north
@group(0) @binding(3) var area: texture_2d<f32>;
@group(0) @binding(4) var search: texture_2d<f32>;
@group(0) @binding(5) var weights: texture_2d<f32>;

override SRGB_INPUT: bool = false;

@vertex
fn vs_main(@builtin(vertex_index) id: u32) -> @builtin(position) vec4f {
    let xy = vec2f(f32((id << 1u) & 2u), f32(id & 2u));
    return vec4f(xy * vec2f(2, -2) + vec2f(-1, 1), 0, 1);
}

fn display_rgb(linear: vec3f) -> vec3f {
    return select(1.055 * pow(linear, vec3f(1.0/2.4)) - 0.055,
                  12.92 * linear, linear <= vec3f(0.0031308));
}

fn linear_rgb(display: vec3f) -> vec3f {
    return select(pow((display + 0.055) / 1.055, vec3f(2.4)),
                  display / 12.92, display <= vec3f(0.04045));
}

// The viewport uses display RGB in a non-sRGB UNORM attachment. Compare its
// stored channels directly, including coverage for black-on-transparent edges.
fn scene_pixel(p: vec2i) -> vec4f {
    let c = textureLoad(source, clamp(p, vec2i(0), vec2i(textureDimensions(source)) - 1), 0);
    // Sampling an sRGB attachment decodes it. Restore the stored display values
    // for the detector only; alpha and the neighborhood pass use native samples.
    if SRGB_INPUT {
        return vec4f(display_rgb(c.rgb), c.a);
    }
    return c;
}

fn contrast(a: vec4f, b: vec4f) -> f32 {
    let d = abs(a - b);
    return max(max(d.r, d.g), max(d.b, d.a));
}

@fragment
fn detect(@builtin(position) position: vec4f) -> @location(0) vec2f {
    let p = vec2i(position.xy);
    let c = scene_pixel(p);
    let x = vec2i(1, 0);
    let y = vec2i(0, 1);
    let delta = vec2f(contrast(c, scene_pixel(p-x)), contrast(c, scene_pixel(p-y)));
    if max(delta.x, delta.y) < 0.1 { return vec2f(0); }
    let opposite = max(contrast(c, scene_pixel(p+x)), contrast(c, scene_pixel(p+y)));
    let far = max(contrast(c, scene_pixel(p-2*x)), contrast(c, scene_pixel(p-2*y)));
    let local = max(max(delta.x, delta.y), max(opposite, far));
    return step(vec2f(max(0.1, 0.5 * local)), delta);
}

// All search coordinates are in pixels, with (0.5, 0.5) at the top-left texel.
fn edge(p: vec2f) -> vec2f {
    return textureSampleLevel(edges, linear_clamp, p / vec2f(textureDimensions(edges)), 0).rg;
}

fn area_lookup(pixel: vec2f) -> vec2f {
    return textureSampleLevel(area, linear_clamp, (pixel + 0.5) / vec2f(textureDimensions(area)), 0).rg;
}

struct DiagonalEnd {
    distance: f32,
    continuation: f32,
    last_edge: vec2f,
}

fn diagonal_end(p: vec2f, direction: vec2f, shifted: bool) -> DiagonalEnd {
    var coord = p;
    var result = DiagonalEnd(-1, 1, vec2f(0));
    for (var i = 0; i < 8 && result.continuation > 0.9; i++) {
        coord += direction;
        var e = edge(coord);
        if shifted { e.x = edge(coord + vec2f(1, 0)).r; }
        result = DiagonalEnd(result.distance + 1, dot(e, vec2f(0.5)), e);
    }
    return result;
}

fn diagonal_area(a: DiagonalEnd, b: DiagonalEnd, crossings: vec2f) -> vec2f {
    let ends = select(crossings, vec2f(0), vec2f(a.continuation, b.continuation) >= vec2f(0.9));
    return area_lookup(vec2f(80, 0) + vec2f(a.distance, b.distance) + 20.0 * ends);
}

fn diagonal_weights(p: vec2f, west: f32) -> vec2f {
    // Exact point samples are the reference shader's non-packed crossing-edge path.
    var result = vec2f(0);
    var a = DiagonalEnd(0, 0, vec2f(0));
    if west > 0 {
        a = diagonal_end(p, vec2f(-1, 1), false);
        a.distance += select(0.0, 1.0, a.last_edge.g > 0.9);
    }
    var b = diagonal_end(p, vec2f(1, -1), false);
    if a.distance + b.distance > 2 {
        let l = p + a.distance * vec2f(-1, 1);
        let r = p + b.distance * vec2f(1, -1);
        let crossings = vec2f(2*edge(l-vec2f(1,0)).g + edge(l).r,
                               2*edge(r+vec2f(1,0)).g + edge(r+vec2f(1,-1)).r);
        result += diagonal_area(a, b, crossings);
    }
    a = diagonal_end(p, vec2f(-1, -1), true);
    b = DiagonalEnd(0, 0, vec2f(0));
    if edge(p+vec2f(1,0)).r > 0 {
        b = diagonal_end(p, vec2f(1, 1), true);
        b.distance += select(0.0, 1.0, b.last_edge.g > 0.9);
    }
    if a.distance + b.distance > 2 {
        let l = p - vec2f(a.distance);
        let r = edge(p + vec2f(b.distance) + vec2f(1,0));
        let crossings = vec2f(2*edge(l-vec2f(1,0)).g + edge(l-vec2f(0,1)).r, 2*r.g + r.r);
        result += diagonal_area(a, b, crossings).gr;
    }
    return result;
}

// In local axis coordinates x is along the edge; y is across it.
fn axis_edge(p: vec2f, vertical: bool) -> vec2f {
    if vertical { return edge(p.yx).gr; }
    return edge(p);
}

fn line_end(start: vec2f, direction: f32, vertical: bool) -> f32 {
    var p = start;
    var e = vec2f(0, 1);
    for (var i = 0; i < 16 && e.g > 0.8281 && e.r == 0; i++) {
        e = axis_edge(p, vertical);
        p.x += direction * 2;
    }
    // Logical SearchTex is 66x33, cropped to 64x16 and vertically flipped.
    let bias = vec2f(select(0.5, 33.5, direction > 0), 32.5);
    let uv = (vec2f(32, -32) * e + bias) / vec2f(64, 16);
    let length = textureSampleLevel(search, linear_clamp, uv, 0).r;
    return p.x - direction * (3.25 - (255.0/127.0) * length);
}

fn line_weights(pos: vec2f, vertical: bool) -> vec2f {
    let p = select(pos, pos.yx, vertical);
    let l = line_end(p + vec2f(-0.25, -0.125), -1, vertical);
    let r = line_end(p + vec2f(1.25, -0.125), 1, vertical);
    let d = abs(round(vec2f(l, r) - p.x));
    let crossing = vec2f(axis_edge(vec2f(l, p.y-0.25), vertical).r,
                         axis_edge(vec2f(r+1, p.y-0.25), vertical).r);
    let areas = area_lookup(16 * round(4 * crossing) + sqrt(d));
    let sides = step(d, d.yx);
    let rounding = 0.75 * sides / (sides.x + sides.y);
    let positive = vec2f(axis_edge(vec2f(l, p.y+1), vertical).r,
                         axis_edge(vec2f(r+1, p.y+1), vertical).r);
    let negative = vec2f(axis_edge(vec2f(l, p.y-2), vertical).r,
                         axis_edge(vec2f(r+1, p.y-2), vertical).r);
    return areas * saturate(1 - vec2f(dot(rounding, positive), dot(rounding, negative)));
}

@fragment
fn calculate_weights(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = position.xy;
    let e = textureLoad(edges, vec2i(p), 0).rg;
    var horizontal = vec2f(0);
    var vertical = vec2f(0);
    if e.g > 0 {
        horizontal = diagonal_weights(p, e.r);
        if any(horizontal > vec2f(0)) { return vec4f(horizontal, 0, 0); }
        horizontal = line_weights(p, false);
    }
    if e.r > 0 { vertical = line_weights(p, true); }
    return vec4f(horizontal, vertical);
}

// UNORM scene colors are premultiplied *after* display encoding. Convert the
// straight color, then restore coverage for filtering transparent output.
fn linear_premul(c: vec4f) -> vec4f {
    if SRGB_INPUT || c.a == 0.0 { return c; }
    return vec4f(linear_rgb(saturate(c.rgb / c.a)) * c.a, c.a);
}

fn store_premul(c: vec4f) -> vec4f {
    if SRGB_INPUT || c.a == 0.0 { return c; }
    return vec4f(display_rgb(saturate(c.rgb / c.a)) * c.a, c.a);
}

@fragment
fn neighborhood(@builtin(position) position: vec4f) -> @location(0) vec4f {
    let p = vec2i(position.xy);
    let last = vec2i(textureDimensions(weights)) - 1;
    let current = textureLoad(weights, p, 0);
    let h = vec2f(textureLoad(weights, min(p + vec2i(1,0), last), 0).a, current.b);
    let v = vec2f(textureLoad(weights, min(p + vec2i(0,1), last), 0).g, current.r);
    let horizontal = max(h.x,h.y) > max(v.x,v.y);
    let w = select(v, h, horizontal);
    let total = w.x + w.y;
    let center = textureLoad(source, p, 0);
    // Material opacity and the selected background are already in the scene color.
    if total < 1e-5 { return center; }
    let axis = select(vec2i(0,1), vec2i(1,0), horizontal);
    let plus = textureLoad(source, min(p + axis, last), 0);
    let minus = textureLoad(source, max(p - axis, vec2i(0)), 0);
    // Each bilinear offset contributes another factor of w when expanding
    // the two samples into texels that can be linearized individually.
    let taps = w * w / total;
    let c = linear_premul(center);
    var filtered = c + taps.x * (linear_premul(plus) - c) + taps.y * (linear_premul(minus) - c);
    if plus.a != center.a || minus.a != center.a {
        // Alpha is already linear. Keep the sampler's subtexel precision so
        // changing RGB transfer never changes an exported coverage byte.
        let size = vec2f(textureDimensions(source));
        let offset = vec2f(axis);
        let a = textureSampleLevel(source, linear_clamp, (position.xy + w.x*offset)/size, 0).a;
        let b = textureSampleLevel(source, linear_clamp, (position.xy - w.y*offset)/size, 0).a;
        let coverage = (w.x*a + w.y*b) / total;
        if filtered.a > 0 { filtered = vec4f(filtered.rgb * (coverage / filtered.a), coverage); }
    }
    return store_premul(filtered);
}
