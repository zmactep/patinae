@group(0) @binding(0) var<uniform> base: u32;
@group(0) @binding(1) var<storage, read_write> indices: array<u32>;

@compute @workgroup_size(256)
fn rebase(@builtin(global_invocation_id) id: vec3<u32>) {
    if id.x < arrayLength(&indices) {
        indices[id.x] += base;
    }
}
