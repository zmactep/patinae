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
        case "$(uname -s)" in
            Darwin) suffix=dylib; prefix=lib ;;
            MINGW*|MSYS*|CYGWIN*) suffix=dll; prefix= ;;
            *) suffix=so; prefix=lib ;;
        esac
        "$cargo_bin" build --locked -p ai-plugin -p hello-plugin
        build_dir=$(cd "${CARGO_TARGET_DIR:-$root/target}" && pwd)
        mkdir "$plugins/libraries"
        cp "$build_dir/debug/${prefix}hello_plugin.$suffix" "$plugins/libraries/"
        PATINAE_PLUGIN_DIR="$plugins/libraries" PATINAE_TEST_COMMAND='hello Alice' \
            PATINAE_TEST_OUTPUT='Greetings from plug-in system, Alice!' \
            "$cargo_bin" test --locked -p patinae-plugin-host configured_library_registers_a_cpu_command_without_a_window -- --ignored
        "$cargo_bin" build --locked -p patinae
        cp "$build_dir/debug/${prefix}ai_plugin.$suffix" "$plugins/libraries/"
        (
            # Isolate adjacent bundled plugins as well as the user's configuration.
            cd "$plugins"
            mkdir bin scripts
            exe=patinae
            if [[ $suffix == dll ]]; then exe=patinae.exe; fi
            ln "$build_dir/debug/$exe" "bin/$exe" || cp "$build_dir/debug/$exe" "bin/$exe"
            export PATINAE_CONFIG_DIR="$PWD/config" PATINAE_PLUGIN_DIR="$PWD/libraries"
            unset DISPLAY WAYLAND_DISPLAY
            run_headless() {
                "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I -c '
import subprocess
import sys
sys.exit(subprocess.run(sys.argv[1:], timeout=30).returncode)
' "bin/$exe" --headless "$@"
            }
            printf '%s\n' 'capabilities' '@ child.pml' 'hello Finished' > 'scripts/batch demo.pml'
            printf '%s\n' 'hello Alice' 'ai status' > scripts/child.pml
            run_headless 'scripts/batch demo.pml' > stdout
            grep -Fxq 'Capabilities:' stdout
            grep -Fxq 'Greetings from plug-in system, Alice!' stdout
            grep -Fxq 'AI: idle' stdout
            grep -Fxq 'Greetings from plug-in system, Finished!' stdout

            printf '%s\n' 'unknown_headless_command' > scripts/child.pml
            status=0
            run_headless 'scripts/batch demo.pml' > stdout 2> stderr || status=$?
            [[ $status == 1 ]]
            grep -Fq 'unknown_headless_command' stderr
            if grep -Fq 'Finished!' stdout; then exit 1; fi
            status=0
            run_headless > stdout 2> stderr || status=$?
            [[ $status == 2 ]]
            grep -Fq 'Usage:' stderr

            printf '%s\n' 'quit 1' 'hello Unreachable' > scripts/quit.pml
            run_headless scripts/quit.pml > stdout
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
        )
        export PATINAE_AI_TEST_LIBRARY="$plugins/libraries/${prefix}ai_plugin.$suffix"
        "$cargo_bin" test --locked -p ai-plugin dynamic_plugin_round_trips_commands_images_and_cancellation -- --ignored --test-threads=1
        ;;
    gpu)
        "$cargo_bin" test --locked -p patinae-render -p raytracer-plugin -p patinae-plugin-host gpu_ -- --ignored --test-threads=1 --nocapture
        ;;
    *) echo 'Usage: scripts/test.sh {clippy|core|workspace|bindings|abi|gpu}' >&2; exit 2 ;;
esac
