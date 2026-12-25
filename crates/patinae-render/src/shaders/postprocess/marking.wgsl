@group(0) @binding(0) var id_tex: texture_2d<u32>;
@group(0) @binding(1) var<storage, read> object_atom_offsets: array<u32>;
@group(0) @binding(2) var<storage, read> marker_lut: array<u32>;

const MARKER_SELECTED: u32 = 1u << 0u;
const MARKER_HOVER: u32 = 1u << 1u;

@vertex
fn vs_main(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
}

fn unpack_object_id(r: u32) -> u32 {
    return (r >> 16u) & 0xFFFu;
}

fn unpack_atom_id(r: u32, g: u32) -> u32 {
    return ((g >> 16u) << 16u) | (r & 0xFFFFu);
}

// The first 4096 words always hold the object offsets. An optional
// second directory points to the per-copy data of partial selections.
fn selected_in_copy(object_id: u32, atom: u32, copy: u32) -> bool {
    if copy == 0u || arrayLength(&object_atom_offsets) <= 4096u {
        return true;
    }
    let base = object_atom_offsets[4096u + object_id];
    if base == 0u {
        return true;
    }
    let limited = object_atom_offsets[base + 1u];
    if (object_atom_offsets[limited + (atom >> 5u)] & (1u << (atom & 31u))) == 0u {
        return true;
    }
    if copy > object_atom_offsets[base] {
        return false;
    }
    var lo = object_atom_offsets[base + copy * 2u];
    var hi = object_atom_offsets[base + copy * 2u + 1u];
    while lo < hi {
        let mid = lo + ((hi - lo) >> 1u);
        let value = object_atom_offsets[mid];
        if value == atom {
            return true;
        }
        if value < atom {
            lo = mid + 1u;
        } else {
            hi = mid;
        }
    }
    return false;
}

@fragment
fn fs_main(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dims = textureDimensions(id_tex);
    let coord = vec2<i32>(floor(pos.xy));
    if coord.x < 0 || coord.y < 0 || coord.x >= i32(dims.x) || coord.y >= i32(dims.y) {
        discard;
    }

    let packed = textureLoad(id_tex, coord, 0).rg;
    if packed.x == 0u && packed.y == 0u {
        discard;
    }

    let object_id = unpack_object_id(packed.x);
    if object_id >= 4096u {
        discard;
    }

    let atom = unpack_atom_id(packed.x, packed.y);
    let global_atom = object_atom_offsets[object_id] + atom;
    if global_atom >= arrayLength(&marker_lut) {
        discard;
    }
    let marker = marker_lut[global_atom];
    let selected = select(0.0, 1.0, (marker & MARKER_SELECTED) != 0u && selected_in_copy(object_id, atom, packed.y & 0xFFFFu));
    let hover = select(0.0, 1.0, (marker & MARKER_HOVER) != 0u);
    if selected == 0.0 && hover == 0.0 {
        discard;
    }
    return vec4<f32>(selected, hover, 0.0, 1.0);
}
