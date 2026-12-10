// Exact indexed geometry for one tile of the flat marching-cubes triangle list.
//
// Every output triangle keeps the flat stream order and corner order. Corner 0 (the provoking
// vertex for `@interpolate(flat)`) maps to a vertex with all 24 bytes identical, so the flat
// owner pair is unchanged; corners 1 and 2 map to any vertex with identical position + normal
// (the first 16 bytes). The number of output vertices is deterministic: one per distinct
// 24-byte corner 0 plus one per distinct 16-byte key that only occurs on corners 1/2.
//
// Pass A (`provoking`, `others`, `count`) measures the vertex count of a tile. Pass B
// (`provoking`, `others`, `compact`, `indices`) writes the vertices and global indices of the
// tile. The output bindings start at an aligned offset at or below the tile's first element;
// `vertex_prefix` / `index_prefix` skip the words that belong to the previous tile.

struct Params {
    // Flat vertices of this tile (multiple of 3).
    n: u32,
    // Hash table size - 1 (power of two, >= 2n).
    mask: u32,
    // Tile slot in `counters` (two words per tile: count, cursor).
    tile: u32,
    // First vertex of this tile in the packed vertex buffer; added to every index.
    vertex_base: u32,
    // Words of `out_vertices` before this tile's first vertex.
    vertex_prefix: u32,
    // Words of `out_indices` before this tile's first index.
    index_prefix: u32,
    _pad0: u32,
    _pad1: u32,
};

const NONE: u32 = 0xffffffffu;
const WORDS: u32 = 6u;

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> flat: array<u32>;
// t24 occupies [0, mask], t16 occupies [mask + 1, 2 * mask + 1]; 0 = empty, else vertex + 1.
@group(0) @binding(2) var<storage, read_write> tables: array<atomic<u32>>;
// [0, n): representative flat vertex of every corner; [n, 2n): compact id of representatives.
@group(0) @binding(3) var<storage, read_write> work: array<u32>;
@group(0) @binding(4) var<storage, read_write> counters: array<atomic<u32>>;
@group(0) @binding(5) var<storage, read_write> out_vertices: array<u32>;
@group(0) @binding(6) var<storage, read_write> out_indices: array<u32>;

fn key_hash(k: u32, words: u32) -> u32 {
    var x = 2166136261u;
    for (var w = 0u; w < words; w = w + 1u) {
        x = (x ^ flat[k * WORDS + w]) * 16777619u;
        x = x ^ (x >> 15u);
    }
    x = x * 0x2c1b3c6du;
    return x ^ (x >> 12u);
}

fn same(a: u32, b: u32, words: u32) -> bool {
    for (var w = 0u; w < words; w = w + 1u) {
        if flat[a * WORDS + w] != flat[b * WORDS + w] { return false; }
    }
    return true;
}

// Inserts vertex `k` into the table at `base` keyed by its first `words` words; returns the winner.
fn insert(k: u32, words: u32, base: u32) -> u32 {
    var s = key_hash(k, words) & p.mask;
    loop {
        let r = atomicCompareExchangeWeak(&tables[base + s], 0u, k + 1u);
        if r.exchanged { return k; }
        if r.old_value == 0u { continue; }
        let o = r.old_value - 1u;
        if same(o, k, words) { return o; }
        s = (s + 1u) & p.mask;
    }
    return NONE;
}

fn find16(k: u32) -> u32 {
    let base = p.mask + 1u;
    var s = key_hash(k, 4u) & p.mask;
    loop {
        let v = atomicLoad(&tables[base + s]);
        if v == 0u { return NONE; }
        if same(v - 1u, k, 4u) { return v - 1u; }
        s = (s + 1u) & p.mask;
    }
    return NONE;
}

fn linear(gid: vec3<u32>, groups: vec3<u32>) -> u32 {
    return gid.x + gid.y * groups.x * 256u;
}

@compute @workgroup_size(256)
fn provoking(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) groups: vec3<u32>) {
    let k = linear(gid, groups) * 3u;
    if k >= p.n { return; }
    let w = insert(k, WORDS, 0u);
    work[k] = w;
    if w == k { _ = insert(k, 4u, p.mask + 1u); }
}

@compute @workgroup_size(256)
fn others(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) groups: vec3<u32>) {
    let k = linear(gid, groups);
    if k >= p.n || k % 3u == 0u { return; }
    let f = find16(k);
    if f != NONE { work[k] = f; } else { work[k] = insert(k, 4u, p.mask + 1u); }
}

@compute @workgroup_size(256)
fn count(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) groups: vec3<u32>) {
    let k = linear(gid, groups);
    if k >= p.n || work[k] != k { return; }
    atomicAdd(&counters[2u * p.tile], 1u);
}

@compute @workgroup_size(256)
fn compact(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) groups: vec3<u32>) {
    let k = linear(gid, groups);
    if k >= p.n || work[k] != k { return; }
    let id = atomicAdd(&counters[2u * p.tile + 1u], 1u);
    work[p.n + k] = id;
    for (var w = 0u; w < WORDS; w = w + 1u) {
        out_vertices[p.vertex_prefix + id * WORDS + w] = flat[k * WORDS + w];
    }
}

@compute @workgroup_size(256)
fn indices(@builtin(global_invocation_id) gid: vec3<u32>, @builtin(num_workgroups) groups: vec3<u32>) {
    let k = linear(gid, groups);
    if k >= p.n { return; }
    out_indices[p.index_prefix + k] = p.vertex_base + work[p.n + work[k]];
}
