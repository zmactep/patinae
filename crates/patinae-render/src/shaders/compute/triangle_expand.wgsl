// {{INCLUDE_STD_VERTEX}}
@group(0) @binding(0) var<storage, read> vertices: array<StdVertex>;
@group(0) @binding(1) var<storage, read> indices: array<u32>;
@group(0) @binding(2) var<storage, read_write> corners: array<StdVertex>;
struct ExpandParams {
    first: u32,
    binding_start: u32,
    face_owners: u32,
    base_vertex: i32,
};
@group(0) @binding(3) var<uniform> parameters: ExpandParams;

fn corner_vertex(index: u32) -> StdVertex {
    let absolute = indices[index] + bitcast<u32>(parameters.base_vertex);
    return vertices[absolute - parameters.binding_start];
}

@compute @workgroup_size(64)
fn expand(@builtin(global_invocation_id) gid: vec3<u32>,
          @builtin(num_workgroups) groups: vec3<u32>) {
    let i = gid.x + gid.y * groups.x * 64u;
    if i < arrayLength(&corners) {
        let first = parameters.first;
        var vertex = corner_vertex(first + i);
        if parameters.face_owners != 0u {
            let face = corner_vertex(first + i - i % 3u);
            vertex.group_id = face.group_id;
            vertex.flags = face.flags;
        }
        corners[i] = vertex;
    }
}
