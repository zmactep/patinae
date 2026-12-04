#!/usr/bin/env bash
# Run with a native adapter and the matching raytracer plugin installed.
set -euo pipefail
binary=$(realpath "${1:?usage: test-headless.sh /path/to/patinae}")
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"
unset DISPLAY WAYLAND_DISPLAY
export PATINAE_CONFIG_DIR="$work/config"
cat > sample.xyz <<'XYZ'
4
asymmetric scene
C 0 0 0
O 1.3 0 0
N 0 2.2 0.5
S 2 -1 1
XYZ
cat > 'batch test.pml' <<'PML'
load sample.xyz, sample
show spheres, sample
orient sample
ray 256, 192, 1
png front.png
png repeated.png
turn y, 55
png turned-raster.png, 256, 192
ray 256, 192, 1
png turned-ray.png
ray 256, 192, 1, direct.png
png after-direct.png
ray 191, 127, 2
png smaller-viewport.png
delete sample
load sample.xyz, sample
show spheres, sample
orient sample
png replacement.png, 256, 192
mset 3
mview store, 1
turn y, 55
mview store, 3
frame 3
png frame-reference.png, 256, 192
frame 1
ray 256, 192, 1
png frame-ray.png
frame 1
png same-frame.png
frame 3
png changed-frame.png, 256, 192
get_view
PML
RUST_LOG=off "$binary" --headless 'batch test.pml' > batch.stdout
grep -Fq 'set_view (' batch.stdout
cmp frame-ray.png same-frame.png
cmp frame-reference.png changed-frame.png
cat > reference.pml <<'PML'
load sample.xyz, sample
show spheres, sample
orient sample
png reference-front.png, 256, 192
turn y, 55
png reference-side.png, 256, 192
set theme, light
set opaque_background, 1
png themed.png, 256, 192
bg_color 0xFAF9F5
png explicit.png, 256, 192
PML
"$binary" --headless reference.pml
cmp front.png repeated.png
cmp turned-ray.png direct.png
cmp turned-ray.png after-direct.png
cmp turned-raster.png reference-side.png
cmp replacement.png reference-front.png
cmp themed.png explicit.png
if cmp -s front.png turned-ray.png; then
    echo 'The ray image did not change after rotating the asymmetric scene' >&2
    exit 1
fi
cat > broken.pml <<'PML'
load missing-file.pdb
png unreachable.png
PML
printf '@broken.pml\n' > parent.pml
if "$binary" --headless parent.pml || test -e unreachable.png; then
    echo 'Expected the nested script failure to stop the batch' >&2
    exit 1
fi
