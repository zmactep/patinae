# Python capture checks through the native headless CLI, run by scripts/test.sh GPU lanes.

stage_scenario() {
    # The GPU lanes build every workspace library before running scenarios.
    stage_library python_plugin "$1"
}

check_scenario() {
    cat > model.xyz <<'XYZ'
3
Asymmetric geometry for camera and color checks
C -2.0 0.0 0.0
O  1.0 0.0 0.0
N  0.0 2.0 1.0
XYZ
    cat > capture.py <<'PY'
import sys
reply = sys._patinae_backend.execute("png plugin.png", True)
assert reply["result"] == {"Ok": None}, reply
PY
    cat > capture.pml <<'PML'
load model.xyz, mol
hide everything
show spheres, mol
color red, mol
set opaque_background, off
orient mol
viewport 320,180
run capture.py
png direct.png
PML
    run_headless capture.pml
    PATINAE_TEST_CAPTURE_DIR="$PWD" workspace_cargo test --locked -p python-plugin --lib \
        backend::headless_python_capture_matches_pml_capture -- --ignored --exact
}
