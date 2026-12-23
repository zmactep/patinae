# Native headless raster captures sourced by scripts/test.sh after its GPU build.
captures=$(mktemp -d "$work/captures.XXXXXX")
trap 'rm -rf "$captures"' EXIT
(
    cd "$captures"
    mkdir libraries
    stage_binaries "$build_dir" patinae-headless
    mkdir -p "$PATINAE_CONFIG_DIR"
    printf '%s\n' 'theme = "dark"' > "$PATINAE_CONFIG_DIR/config.toml"
    cat > model.xyz <<'XYZ'
3
Asymmetric geometry for camera and color checks
C -2.0 0.0 0.0
O  1.0 0.0 0.0
N  0.0 2.0 1.0
XYZ
    cat > render.pml <<'PML'
capabilities
load model.xyz, mol
hide everything
show spheres, mol
color red, mol
set opaque_background, off
orient mol
viewport
viewport 320,180
png red.png
png half.png, width=160
png square.png, 200, 200
png restored.png
set opaque_background, on
png opaque.png
set opaque_background, off
scene Home, store
view Home, store
turn y, 65
png rotated.png
scene Home
png recalled-scene.png
turn y, 65
view Home, recall, 1
png recalled-view.png
turn y, 65
set_color batch_color, [255, 0, 0]
color batch_color, mol
png palette-red.png
set_color batch_color, [0, 0, 255]
png palette-blue.png
color blue, mol
png blue.png
set opaque_background, on
set theme, light; png light.png
bg_color green
set theme, dark
png explicit-bg.png
PML
    # A late macOS allocator re-exec would replay the first statement.
    unset MallocLargeCache
    PATINAE_RENDER_MEMORY_PROFILE=lite run_headless render.pml >stdout
    [[ $(grep -Fxc 'Capabilities:' stdout) == 1 ]]
    grep -Fq 'Viewport: 1024 x 768' stdout
    # Keep prior output intact when an active device rejects the dimensions.
    printf '%s\n' 'existing file' > expected
    cp expected protected.png
    printf '%s\n' 'png warmup.png, 32, 32' 'png protected.png, 1000000, 2' \
        'png unreachable.png' > oversized.pml
    status=0
    run_headless oversized.pml > stdout 2> stderr || status=$?
    [[ $status == 1 && -s warmup.png && ! -e unreachable.png ]]
    cmp expected protected.png
)
PATINAE_TEST_CAPTURE_DIR="$captures" "$cargo_bin" test --locked -p patinae-native --lib \
    headless::headless_raster_images_follow_viewport_camera_and_color -- --ignored --exact
