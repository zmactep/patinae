// Corner addressing for `StdVertex` triangle lists. Mirrors
// `TriangleSourceParams` in `artifact_gpu/layout.rs`.
//
// Including shaders declare `std_vertex_words` (the bound vertex range),
// `triangle_indices` (u32 corner indices, or a placeholder for flat lists) and a
// `params.source: TriangleSource` uniform field.
struct TriangleSource {
    index_mode: u32,
    index_word_base: u32,
    vertex_word_base: u32,
    vertex_begin: u32,
    vertex_end: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

// Vertex used by `corner` of the representation's triangle list.
fn corner_vertex(corner: u32) -> u32 {
    if params.source.index_mode == 0u {
        return corner;
    }
    return triangle_indices[params.source.index_word_base + corner];
}

// Indexed corners must stay inside the representation's declared vertex range.
fn corner_vertex_in_range(vertex_index: u32) -> bool {
    return params.source.index_mode == 0u
        || (vertex_index >= params.source.vertex_begin && vertex_index < params.source.vertex_end);
}

fn vertex_word(vertex_index: u32, lane: u32) -> u32 {
    return std_vertex_words[vertex_index * 6u + lane - params.source.vertex_word_base];
}

fn vertex_position(vertex_index: u32) -> vec3<f32> {
    return vec3<f32>(
        bitcast<f32>(vertex_word(vertex_index, 0u)),
        bitcast<f32>(vertex_word(vertex_index, 1u)),
        bitcast<f32>(vertex_word(vertex_index, 2u)),
    );
}

fn vertex_normal_oct(vertex_index: u32) -> u32 {
    return vertex_word(vertex_index, 3u);
}

fn vertex_group_id(vertex_index: u32) -> u32 {
    return vertex_word(vertex_index, 4u);
}
