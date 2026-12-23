# AI dynamic library checks, run by scripts/test-abi.sh; status also joins the CLI batch.
batch_command='ai status'
batch_output='AI: idle'

stage_scenario() {
    workspace_cargo build --locked -p ai-plugin
    stage_library ai_plugin "$1"
}

check_scenario() {
    PATINAE_AI_TEST_LIBRARY="$PWD/libraries/${prefix}ai_plugin.$suffix" \
        workspace_cargo test --locked -p ai-plugin dynamic_plugin_round_trips_commands_images_and_cancellation -- --ignored --test-threads=1
}
