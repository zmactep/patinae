#!/usr/bin/env bash
# Run the same test lanes locally and in CI, without touching installed files.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
uv_bin=${UV:-uv}
cargo_bin=${CARGO:-cargo}
# Test only the default workspace members.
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
        source "$root/scripts/test-abi.sh"
        ;;
    gpu|gpu-headless)
        packages=(--workspace)
        filter=gpu_
        # The headless GPU lane must not build the desktop application.
        if [[ $1 == gpu-headless ]]; then
            packages+=(--exclude patinae)
            filter=gpu_headless_
        fi
        "$cargo_bin" build --locked "${packages[@]}" --lib --bin patinae-headless
        build_dir=$(cd "${CARGO_TARGET_DIR:-$root/target}" && pwd)
        # Ignored GPU contracts may stage these fresh build outputs.
        export PATINAE_TEST_BUILD_DIR="$build_dir/debug"
        "$cargo_bin" test --locked "${packages[@]}" "$filter" -- --ignored --test-threads=1 --nocapture
        source "$root/scripts/test-cli.sh"
        source "$root/scripts/test-headless-raster.sh"
        run_scenarios gpu patinae-headless
        ;;
    *) echo 'Usage: scripts/test.sh {clippy|core|workspace|bindings|headless|abi|gpu|gpu-headless}' >&2; exit 2 ;;
esac
