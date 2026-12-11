// {{INCLUDE_STD_VERTEX}}
@group(0) @binding(0) var<storage, read> vertices: array<StdVertex>;
@group(0) @binding(1) var<storage, read> indices: array<u32>;
@group(0) @binding(2) var<storage, read_write> corners: array<StdVertex>;
struct ExpandParams {
    first: u32,
    vertex_base: u32,
    face_owners: u32,
    padding: u32,
};
@group(0) @binding(3) var<uniform> parameters: ExpandParams;

@compute @workgroup_size(64)
fn expand(@builtin(global_invocation_id) gid: vec3<u32>,
          @builtin(num_workgroups) groups: vec3<u32>) {
    let i = gid.x + gid.y * groups.x * 64u;
    if i < arrayLength(&corners) {
        let first = parameters.first;
        var vertex = vertices[indices[first + i] - parameters.vertex_base];
        if parameters.face_owners != 0u {
            let face = vertices[indices[first + i - i % 3u] - parameters.vertex_base];
            vertex.group_id = face.group_id;
            vertex.flags = face.flags;
        }
        corners[i] = vertex;
    }
}
