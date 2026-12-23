#!/usr/bin/env bash
# Run the same test lanes locally and in CI, without touching installed plugins.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
uv_bin=${UV:-uv}
cargo_bin=${CARGO:-cargo}
# Default workspace members contain the core and application, without plugins.
if [[ "${1:-}" == core ]]; then
    exec "$cargo_bin" test --locked --no-fail-fast
fi
if [[ "${1:-}" == headless ]]; then
    graph=$("$cargo_bin" tree --locked -p patinae-native --target all -e normal,build,dev --prefix none)
    if grep -E '^(slint |slint-|i-slint-)' <<< "$graph"; then
        echo 'Slint dependency in the headless package' >&2
        exit 1
    fi
    "$cargo_bin" build --locked -p patinae-native --bin patinae-headless
    "$cargo_bin" test --locked -p patinae-native
    exec "$cargo_bin" clippy --locked -p patinae-native --all-targets -- -D warnings
fi
python_version=${PATINAE_TEST_PYTHON_VERSION:-3.13}
export PYO3_PYTHON
PYO3_PYTHON=$("$uv_bin" python find --system --python-preference only-managed "$python_version")
# Embedded PyO3 binaries do not get uv's interpreter startup path discovery.
export PYTHONHOME
PYTHONHOME=$("$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I -c 'import sys; print(sys.base_prefix)')
# Linux must locate libpython before an embedded interpreter can use PYTHONHOME.
if [[ "$(uname -s)" == Linux ]]; then
    python_lib_dir=$("$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I -c 'import sysconfig; print(sysconfig.get_config_var("LIBDIR"))')
    export LD_LIBRARY_PATH="$python_lib_dir${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
fi
work="$root/target/test-runtime"
mkdir -p "$work"
case "$(uname -s)" in
    Darwin) suffix=dylib; prefix=lib; exe_suffix= ;;
    MINGW*|MSYS*|CYGWIN*) suffix=dll; prefix=; exe_suffix=.exe ;;
    *) suffix=so; prefix=lib; exe_suffix= ;;
esac

# Run a staged binary so discovery sees only the configured fixture libraries.
stage_binaries() {
    local build_dir=$1
    shift
    mkdir bin
    local name
    for name in "$@"; do
        ln "$build_dir/debug/$name$exe_suffix" "bin/$name$exe_suffix" || cp "$build_dir/debug/$name$exe_suffix" bin/
    done
    export PATINAE_CONFIG_DIR="$PWD/config" PATINAE_PLUGIN_DIR="$PWD/libraries"
    unset DISPLAY WAYLAND_DISPLAY
}

run_cli() {
    "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I -c '
import subprocess
import sys
sys.exit(subprocess.run(sys.argv[1:], timeout=30).returncode)
' "$@"
}

run_headless() {
    run_cli "bin/patinae-headless$exe_suffix" "$@"
}

case "${1:-}" in
    clippy)
        "$cargo_bin" clippy --locked --workspace --all-targets -- -D warnings
        ;;
    workspace)
        "$cargo_bin" test --locked --workspace --no-fail-fast
        ;;
    bindings)
        "$cargo_bin" test --locked --manifest-path python/Cargo.toml --lib
        "$cargo_bin" test --locked --manifest-path web/Cargo.toml --lib
        unset PYTHONHOME
        # Rust cache cleanup strips non-Cargo files from target directories.
        # Keep the wheel environment outside that cache and fresh for each run.
        runtime=$(mktemp -d "${TMPDIR:-/tmp}/patinae-test-bindings.XXXXXX")
        trap 'rm -rf "$runtime"' EXIT
        env_dir="$runtime/python"
        "$uv_bin" venv --python "$PYO3_PYTHON" "$env_dir"
        test_python="$env_dir/bin/python"
        if [[ ! -x "$test_python" ]]; then test_python="$env_dir/Scripts/python.exe"; fi
        "$uv_bin" pip install --python "$test_python" 'maturin>=1,<2' 'pytest>=7' 'numpy>=1.20'
        wheels="$runtime/wheels"
        mkdir -p "$wheels"
        # maturin needs clang to interpret its Darwin linker arguments.
        if [[ "$(uname -s)" == Darwin ]]; then
            export CARGO_TARGET_AARCH64_APPLE_DARWIN_LINKER=clang
            export CARGO_TARGET_X86_64_APPLE_DARWIN_LINKER=clang
        fi
        "$uv_bin" run --no-project --python "$test_python" python -m maturin build \
            --locked --manifest-path python/Cargo.toml --interpreter "$PYO3_PYTHON" --out "$wheels"
        "$uv_bin" pip install --python "$test_python" --reinstall --no-deps "$wheels"/*.whl
        # Isolated mode excludes cwd/PYTHONPATH; importlib prevents pytest from
        # prepending the source package. Assert the wheel is actually imported.
        cd "$work"
        "$uv_bin" run --no-project --python "$test_python" python -I -c \
            'import pathlib, patinae, sys; p = pathlib.Path(patinae.__file__).resolve(); assert p.is_relative_to(pathlib.Path(sys.prefix).resolve()), p; print("Installed wheel:", p)'
        "$uv_bin" run --no-project --python "$test_python" python -I -m pytest \
            --import-mode=importlib "$root/python/tests" -q
        ;;
    abi)
        plugins=$(mktemp -d "$work/plugins.XXXXXX")
        trap 'rm -rf "$plugins"' EXIT
        "$cargo_bin" build --locked -p ai-plugin -p hello-plugin
        build_dir=$(cd "${CARGO_TARGET_DIR:-$root/target}" && pwd)
        mkdir "$plugins/libraries"
        cp "$build_dir/debug/${prefix}hello_plugin.$suffix" "$plugins/libraries/"
        PATINAE_PLUGIN_DIR="$plugins/libraries" PATINAE_TEST_COMMAND='hello Alice' \
            PATINAE_TEST_OUTPUT='Greetings from plug-in system, Alice!' \
            "$cargo_bin" test --locked -p patinae-plugin-host configured_library_registers_a_cpu_command_without_a_window -- --ignored
        "$cargo_bin" build --locked -p patinae-native --bin patinae-headless
        "$cargo_bin" build --locked -p patinae
        if [[ $suffix != dll ]]; then
            "$cargo_bin" build --locked -p ipc-plugin
            mkdir "$plugins/stdin-libraries"
            cp "$build_dir/debug/${prefix}ipc_plugin.$suffix" "$plugins/libraries/${prefix}hello_plugin.$suffix" "$plugins/stdin-libraries/"
        fi
        cp "$build_dir/debug/${prefix}ai_plugin.$suffix" "$plugins/libraries/"
        (
            cd "$plugins"
            mkdir scripts
            stage_binaries "$build_dir" patinae-headless patinae
            # GL is excluded by native GPU policy, including on machines with a GPU.
            export WGPU_BACKEND=gl
            printf '%s\n' 'capabilities' '@ child.pml' 'hello Finished' > 'scripts/batch demo.pml'
            printf '%s\n' 'hello Alice' 'ai status' > scripts/child.pml
            run_headless 'scripts/batch demo.pml' > stdout
            grep -Fxq 'Capabilities:' stdout
            grep -Fxq 'Greetings from plug-in system, Alice!' stdout
            grep -Fxq 'AI: idle' stdout
            grep -Fxq 'Greetings from plug-in system, Finished!' stdout
            run_cli "bin/patinae$exe_suffix" --headless 'scripts/batch demo.pml' > desktop.stdout
            cmp stdout desktop.stdout

            printf '%s\n' 'unknown_headless_command' > scripts/child.pml
            status=0
            run_headless 'scripts/batch demo.pml' > stdout 2> stderr || status=$?
            [[ $status == 1 ]]
            grep -Fq 'unknown_headless_command' stderr
            if grep -Fq 'Finished!' stdout; then exit 1; fi
            status=0
            run_cli "bin/patinae$exe_suffix" --headless 'scripts/batch demo.pml' > desktop.stdout 2> desktop.stderr || status=$?
            [[ $status == 1 ]]
            cmp stdout desktop.stdout
            grep -Fq 'unknown_headless_command' desktop.stderr
            status=0
            run_headless > stdout 2> stderr || status=$?
            [[ $status == 2 ]]
            grep -Fxq 'Usage: patinae-headless FILE.pml' stderr
            status=0
            run_cli "bin/patinae$exe_suffix" --headless > desktop.stdout 2> desktop.stderr || status=$?
            [[ $status == 2 ]]
            grep -Fxq 'Usage: patinae --headless FILE.pml' desktop.stderr

            printf '%s\n' 'quit 1' 'hello Unreachable' > scripts/quit.pml
            run_headless scripts/quit.pml > stdout
            if grep -Fq 'Unreachable' stdout; then exit 1; fi

            for cli in "bin/patinae-headless$exe_suffix" "bin/patinae$exe_suffix"; do
                args=("$cli")
                if [[ $cli == "bin/patinae$exe_suffix" ]]; then args+=(--headless); fi
                run_cli "${args[@]}" --stdin scripts/quit.pml </dev/null > stdout
                if grep -Fq 'Unreachable' stdout; then exit 1; fi
                status=0
                run_cli "${args[@]}" --stdin invalid.txt > stdout 2> stderr || status=$?
                [[ $status == 2 ]]
                status=0
                run_cli "${args[@]}" --hold </dev/null > stdout 2> stderr || status=$?
                [[ $status == 2 ]]
                stdin_plugins="$plugins/libraries"
                if [[ $suffix != dll ]]; then
                    stdin_plugins="$plugins/stdin-libraries"
                fi
                PATINAE_PLUGIN_DIR="$stdin_plugins" \
                    "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I "$root/scripts/test-headless-stdin.py" "${args[@]}"
            done

            printf '%s\n' 'existing file' > expected
            cp expected protected.png
            printf '%s\n' 'png protected.png' 'hello Unreachable' > scripts/capture.pml
            status=0
            run_headless scripts/capture.pml > stdout 2> stderr || status=$?
            [[ $status == 1 ]]
            grep -Eiq 'adapter|backend' stderr
            cmp expected protected.png
            if grep -Fq 'Unreachable' stdout; then exit 1; fi

            printf '%s\n' 'invalid = [' > config/config.toml
            status=0
            run_headless scripts/quit.pml > stdout 2> stderr || status=$?
            [[ $status == 1 ]]
            grep -Fq 'config.toml' stderr

            printf '%s\n' '[[plugin]]' 'path = "missing-library"' > config/config.toml
            status=0
            run_headless scripts/quit.pml > stdout 2> stderr || status=$?
            [[ $status == 1 ]]
            grep -Fq 'missing-library' stderr
            status=0
            run_headless --stdin > stdout 2> stderr || status=$?
            [[ $status == 1 ]]
            grep -Fq 'missing-library' stderr
        )
        export PATINAE_AI_TEST_LIBRARY="$plugins/libraries/${prefix}ai_plugin.$suffix"
        "$cargo_bin" test --locked -p ai-plugin dynamic_plugin_round_trips_commands_images_and_cancellation -- --ignored --test-threads=1
        ;;
    gpu|gpu-headless)
        if [[ $1 == gpu ]]; then
            "$cargo_bin" test --locked -p patinae -p patinae-native -p patinae-render -p raytracer-plugin -p patinae-plugin-host gpu_ -- --ignored --test-threads=1 --nocapture
        fi
        "$cargo_bin" build --locked -p patinae-native -p python-plugin -p raytracer-plugin
        build_dir=$(cd "${CARGO_TARGET_DIR:-$root/target}" && pwd)
        captures=$(mktemp -d "$work/captures.XXXXXX")
        trap 'rm -rf "$captures"' EXIT
        (
            cd "$captures"
            mkdir libraries
            cp "$build_dir/debug/${prefix}python_plugin.$suffix" libraries/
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
            cat > capture.py <<'PY'
import sys
reply = sys._patinae_backend.execute("png plugin.png", True)
assert reply["result"] == {"Ok": None}, reply
PY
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
run capture.py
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

            cp "$build_dir/debug/${prefix}raytracer_plugin.$suffix" libraries/
            cat > ray.pml <<'PML'
load model.xyz, mol
hide everything
show spheres, mol
orient mol
viewport 160, 90
color red, mol
set ray_opaque_background, 0
ray 320, 180, 2, ray-red.png
ray 320, 180, 2
png ray-stored.png
scene RayHome, store
color blue, mol
ray 320, 180, 2, ray-blue.png
turn y, 65
ray 320, 180, 2, ray-rotated.png
scene RayHome
ray 320, 180, 2, ray-restored.png
PML
            run_headless ray.pml
        )
        PATINAE_TEST_CAPTURE_DIR="$captures" "$cargo_bin" test --locked -p patinae-native --lib \
            -- --ignored --exact headless::headless_raster_images_follow_viewport_camera_and_color \
            headless::headless_ray_exports_match_stored_images
        ;;
    *) echo 'Usage: scripts/test.sh {clippy|core|workspace|bindings|headless|abi|gpu|gpu-headless}' >&2; exit 2 ;;
esac
