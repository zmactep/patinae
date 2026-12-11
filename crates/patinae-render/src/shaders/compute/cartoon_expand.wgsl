// {{INCLUDE_STD_VERTEX}}
@group(0) @binding(0) var<storage, read> vertices: array<StdVertex>;
@group(0) @binding(1) var<storage, read> indices: array<u32>;
@group(0) @binding(2) var<storage, read_write> corners: array<StdVertex>;
@group(0) @binding(3) var<uniform> first: u32;

@compute @workgroup_size(64)
fn expand(@builtin(global_invocation_id) gid: vec3<u32>,
          @builtin(num_workgroups) groups: vec3<u32>) {
    let i = gid.x + gid.y * groups.x * 64u;
    if i < arrayLength(&corners) {
        corners[i] = vertices[indices[first + i]];
    }
}
