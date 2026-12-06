//! Run a script to completion on the native CPU session.
use std::error::Error;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use patinae_cmd::tasks::TaskOutcomeStatus;
use patinae_framework::message::AppMessage;
use patinae_framework::model::OutputKind;
use patinae_plugin_host::{PluginHost, PluginLoadSession};

// Use the native host timer cadence while waiting for plugin or worker replies.
const POLL_INTERVAL: Duration = Duration::from_millis(16);
const VIEWPORT_SIZE: (u32, u32) = (1, 1);

pub(crate) fn run(path: &Path) -> Result<(), Box<dyn Error>> {
    // Use the same command quoting as a nested PML include.
    let command = format!("run {}", serde_json::to_string(path)?);
    let mut kernel = crate::native_kernel();
    let mut plugins = PluginHost::new();
    let mut loading = PluginLoadSession::discover(crate::native_plugin_discovery(&mut kernel))?;
    while !loading.finished() {
        let update = loading.tick(&mut plugins, &mut kernel.executor);
        if let Some(error) = update.error {
            return Err(error.into());
        }
        if !loading.finished() {
            std::thread::sleep(POLL_INTERVAL);
        }
    }

    let mut command_names = kernel
        .executor
        .registry()
        .names()
        .map(str::to_owned)
        .collect();
    let setting_names = patinae_settings::setting_names();
    let stream = kernel.output.stream_messages();
    let execution = kernel.execute_command(&command, false, None, VIEWPORT_SIZE)?;
    let &[root] = execution.task_ids.as_slice() else {
        return Err("run did not start a script task".into());
    };

    loop {
        plugins.poll_session(
            &mut kernel,
            None,
            VIEWPORT_SIZE,
            &mut command_names,
            &setting_names,
        );
        let mut quit = false;
        for message in kernel.process_messages(None, VIEWPORT_SIZE) {
            match message {
                AppMessage::Quit => quit = true,
                AppMessage::ShowWindow
                | AppMessage::HideWindow
                | AppMessage::RecordRecentFile { .. } => continue,
                _ => {}
            }
            plugins.broadcast(&message, &mut kernel.bus);
        }
        let progressed = !quit && kernel.process_async_tasks(None, VIEWPORT_SIZE);
        for message in stream.try_iter() {
            match message.kind {
                OutputKind::Normal | OutputKind::Info => {
                    writeln!(io::stdout().lock(), "{}", message.text)?
                }
                OutputKind::Warning | OutputKind::Error => {
                    writeln!(io::stderr().lock(), "{}", message.text)?
                }
                OutputKind::Command | OutputKind::Timing => {}
            }
        }
        if let Some(outcome) = kernel.tasks.get(root)?.outcome {
            return match outcome.status {
                TaskOutcomeStatus::Success { .. } => Ok(()),
                TaskOutcomeStatus::Failure { error } => Err(error.into()),
                TaskOutcomeStatus::Cancelled { reason } => Err(reason.into()),
            };
        }
        if quit {
            return Ok(());
        }
        if !progressed {
            std::thread::sleep(POLL_INTERVAL);
        }
    }
}
