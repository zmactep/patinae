# hello command checks through the plugin host and both native CLIs, run by scripts/test-abi.sh.
hello_scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
batch_command='hello Alice'
batch_output='Greetings from plug-in system, Alice!'

stage_scenario() {
    workspace_cargo build --locked -p hello-plugin
    stage_library hello_plugin "$1"
}

check_scenario() {
    PATINAE_TEST_COMMAND="$batch_command" PATINAE_TEST_OUTPUT="$batch_output" \
        workspace_cargo test --locked -p patinae-plugin-host configured_library_registers_a_cpu_command_without_a_window -- --ignored

    mkdir scripts
    printf '%s\n' 'capabilities' '@ child.pml' 'hello Finished' > 'scripts/batch demo.pml'
    printf '%s\n' "$batch_command" > scripts/child.pml
    run_headless 'scripts/batch demo.pml' > stdout
    grep -Fxq 'Capabilities:' stdout
    grep -Fxq "$batch_output" stdout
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

    "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I "$hello_scripts/test-stdin.py" "bin/patinae-headless$exe_suffix"
    "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I "$hello_scripts/test-stdin.py" "bin/patinae$exe_suffix" --headless
}
