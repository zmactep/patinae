@group(0) @binding(0) var<storage, read> counts: array<u32>;
@group(0) @binding(1) var<storage, read_write> params: array<u32>;
@group(0) @binding(2) var<storage, read_write> args: array<u32>;

@compute @workgroup_size(1)
fn prepare() {
    let n = counts[0];
    params[0] = n;
    params[1] = (1u << (32u - countLeadingZeros(max(n, 8u) - 1u))) - 1u;
    // Two indirect dispatches, for provoking corners and for all corners.
    args[0] = (n / 3u + 255u) / 256u;
    args[1] = 1u;
    args[2] = 1u;
    args[3] = (n + 255u) / 256u;
    args[4] = 1u;
    args[5] = 1u;
}
