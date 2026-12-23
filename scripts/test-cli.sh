# Shared preparation for native CLI integration checks sourced by scripts/test.sh.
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

# Run Cargo from the workspace root, where a relative CARGO_TARGET_DIR is resolved.
workspace_cargo() (
    cd "$root"
    "$cargo_bin" "$@"
)

# Copy a freshly built dynamic library into a staging directory.
stage_library() {
    cp "$build_dir/debug/$prefix$1.$suffix" "$2/"
}

# Run every owner's scripts/test-LANE.sh from a fresh directory with staged binaries.
# A scenario defines stage_scenario DIR, which stages only its own libraries for
# check_scenario. It may also set batch_command and batch_output to join one batch
# that every staged binary runs with the libraries of all joining scenarios.
run_scenarios() (
    lane=$1
    shift
    staged=$(mktemp -d "$work/$lane.XXXXXX")
    trap 'rm -rf "$staged"' EXIT
    mkdir -p "$staged/batch/libraries"
    for scenario in "$root"/plugins/*/scripts/"test-$lane.sh"; do
        if [[ ! -e $scenario ]]; then continue; fi
        echo "Running $scenario"
        (
            cd "$(mktemp -d "$staged/check.XXXXXX")"
            mkdir libraries
            stage_binaries "$build_dir" "$@"
            unset batch_command batch_output
            source "$scenario"
            stage_scenario libraries
            if [[ -n ${batch_command:-} ]]; then
                cp libraries/* "$staged/batch/libraries/"
                printf '%s\n' "$batch_command" >> "$staged/batch/batch.pml"
                printf '%s\n' "$batch_output" >> "$staged/batch/expected"
            fi
            check_scenario
        )
    done
    if [[ ! -e $staged/batch/batch.pml ]]; then exit 0; fi
    echo "Running the joint $lane batch"
    cd "$staged/batch"
    stage_binaries "$build_dir" "$@"
    for name in "$@"; do
        args=("bin/$name$exe_suffix")
        if [[ $name == patinae ]]; then args+=(--headless); fi
        run_cli "${args[@]}" batch.pml > "$name.stdout"
        while IFS= read -r line; do
            grep -Fxq "$line" "$name.stdout"
        done < expected
        cmp "$name.stdout" "$1.stdout"
    done
)
