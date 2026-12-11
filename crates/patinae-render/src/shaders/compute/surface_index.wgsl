// Exact indexed geometry for one tile of the flat marching-cubes triangle list.
//
// Every output triangle keeps the flat stream order and corner order. Corner 0 (the provoking
// vertex for `@interpolate(flat)`) maps to a vertex with all 24 bytes identical, so the flat
// owner pair is unchanged; corners 1 and 2 map to any vertex with identical position + normal
// (the first 16 bytes). The number of output vertices is deterministic: one per distinct
// 24-byte corner 0 plus one per distinct 16-byte key that only occurs on corners 1/2.
//
// Each dispatch handles one tile. The two tables distinguish provoking corners
// by all six words and all other corners by position and packed normal.
struct Params {
    n: u32,
    mask: u32,
};

const NONE: u32 = 0xffffffffu;
const WORDS: u32 = 6u;

@group(0) @binding(0) var<uniform> p: Params;
@group(0) @binding(1) var<storage, read> flat: array<u32>;
// t24 occupies [0, mask], t16 occupies [mask + 1, 2 * mask + 1]; 0 = empty, else vertex + 1.
@group(0) @binding(2) var<storage, read_write> tables: array<atomic<u32>>;
// Compact vertex ID at the flat index of each representative.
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

@compute @workgroup_size(256)
fn stream_clear(@builtin(global_invocation_id) gid: vec3<u32>,
                @builtin(num_workgroups) groups: vec3<u32>) {
    let stride = groups.x * 256u;
    for (var i = gid.x; i < (p.mask + 1u) * 2u; i += stride) {
        atomicStore(&tables[i], 0u);
    }
}

var<workgroup> unique_in_group: atomic<u32>;
var<workgroup> compact_base: u32;

// Reserve compact IDs once per workgroup after every lane has counted its winner.
fn write_representative(corner: u32, fresh: bool, lane: u32) {
    var local = 0u;
    if fresh {
        local = atomicAdd(&unique_in_group, 1u);
    }
    workgroupBarrier();
    if lane == 0u {
        compact_base = atomicAdd(&counters[2], atomicLoad(&unique_in_group));
    }
    workgroupBarrier();
    if fresh {
        let id = compact_base + local;
        work[corner] = id;
        for (var w = 0u; w < WORDS; w++) {
            out_vertices[id * WORDS + w] = flat[corner * WORDS + w];
        }
    }
}

@compute @workgroup_size(256)
fn stream_provoking(@builtin(global_invocation_id) gid: vec3<u32>,
                    @builtin(local_invocation_index) lane: u32) {
    let corner = gid.x * 3u;
    var fresh = false;
    if corner < p.n {
        let winner = insert(corner, WORDS, 0u);
        out_indices[corner] = winner;
        fresh = winner == corner;
        if fresh {
            _ = insert(corner, 4u, p.mask + 1u);
        }
    }
    write_representative(corner, fresh, lane);
}

@compute @workgroup_size(256)
fn stream_others(@builtin(global_invocation_id) gid: vec3<u32>,
                 @builtin(local_invocation_index) lane: u32) {
    let corner = gid.x;
    var fresh = false;
    if corner < p.n && corner % 3u != 0u {
        let winner = insert(corner, 4u, p.mask + 1u);
        out_indices[corner] = winner;
        fresh = winner == corner;
    }
    write_representative(corner, fresh, lane);
}

@compute @workgroup_size(256)
fn stream_resolve(@builtin(global_invocation_id) gid: vec3<u32>) {
    let corner = gid.x;
    if corner < p.n {
        out_indices[corner] = work[out_indices[corner]];
    }
}
