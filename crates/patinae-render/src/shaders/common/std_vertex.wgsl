// Storage layout of representations::mesh::StdVertex. Three position scalars keep the
// stride at 24 bytes even in a storage array, where vec3<f32> has 16-byte alignment.
struct StdVertex {
    px: f32,
    py: f32,
    pz: f32,
    normal_oct: u32,
    group_id: u32,
    flags: u32,
};
