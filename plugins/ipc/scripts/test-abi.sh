# IPC socket checks through both native stdin CLIs, run by scripts/test-abi.sh.
ipc_scripts=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

stage_scenario() {
    # Unix domain sockets are unavailable on Windows.
    if [[ $suffix != dll ]]; then
        workspace_cargo build --locked -p ipc-plugin
        stage_library ipc_plugin "$1"
    fi
}

check_scenario() {
    if [[ $suffix == dll ]]; then return; fi
    "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I "$ipc_scripts/test-stdin.py" "bin/patinae-headless$exe_suffix"
    "$uv_bin" run --no-project --python "$PYO3_PYTHON" python -I "$ipc_scripts/test-stdin.py" "bin/patinae$exe_suffix" --headless
}
