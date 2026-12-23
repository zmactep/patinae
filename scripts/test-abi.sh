# Native CLI checks and owners' dynamic library scenarios, sourced by scripts/test.sh.
source "$root/scripts/test-cli.sh"
cli=$(mktemp -d "$work/cli.XXXXXX")
trap 'rm -rf "$cli"' EXIT
"$cargo_bin" build --locked -p patinae-native --bin patinae-headless
"$cargo_bin" build --locked -p patinae
build_dir=$(cd "${CARGO_TARGET_DIR:-$root/target}" && pwd)
(
    cd "$cli"
    mkdir scripts libraries
    stage_binaries "$build_dir" patinae-headless patinae
    # GL is excluded by native GPU policy, including on machines with a GPU.
    export WGPU_BACKEND=gl
    status=0
    run_headless > stdout 2> stderr || status=$?
    [[ $status == 2 ]]
    grep -Fxq 'Usage: patinae-headless FILE.pml' stderr
    status=0
    run_cli "bin/patinae$exe_suffix" --headless > desktop.stdout 2> desktop.stderr || status=$?
    [[ $status == 2 ]]
    grep -Fxq 'Usage: patinae --headless FILE.pml' desktop.stderr

    # The built-in viewport report marks commands that must not run.
    printf '%s\n' 'quit 1' 'viewport' > scripts/quit.pml
    run_headless scripts/quit.pml > stdout
    if grep -Fq 'Viewport:' stdout; then exit 1; fi

    for cli in "bin/patinae-headless$exe_suffix" "bin/patinae$exe_suffix"; do
        args=("$cli")
        if [[ $cli == "bin/patinae$exe_suffix" ]]; then args+=(--headless); fi
        run_cli "${args[@]}" --stdin scripts/quit.pml </dev/null > stdout
        if grep -Fq 'Viewport:' stdout; then exit 1; fi
        status=0
        run_cli "${args[@]}" --stdin invalid.txt > stdout 2> stderr || status=$?
        [[ $status == 2 ]]
        status=0
        run_cli "${args[@]}" --hold </dev/null > stdout 2> stderr || status=$?
        [[ $status == 2 ]]
    done

    printf '%s\n' 'existing file' > expected
    cp expected protected.png
    printf '%s\n' 'png protected.png' 'viewport' > scripts/capture.pml
    status=0
    run_headless scripts/capture.pml > stdout 2> stderr || status=$?
    [[ $status == 1 ]]
    grep -Eiq 'adapter|backend' stderr
    cmp expected protected.png
    if grep -Fq 'Viewport:' stdout; then exit 1; fi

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
WGPU_BACKEND=gl run_scenarios abi patinae-headless patinae
