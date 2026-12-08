//! Schedule the startup file and stdin commands against the kernel's root task.
use std::error::Error;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use patinae_cmd::tasks::{TaskId, TaskOutcomeStatus};
use patinae_framework::kernel::AppKernel;

use super::input::{Input, StdinCommands};
use super::{renderer::RasterTarget, Launch, OutputPipe, INITIAL_VIEWPORT};

pub(super) struct Scripts {
    root: Option<TaskId>,
    input: Option<StdinCommands>,
    eof_status: ExitCode,
}

impl Scripts {
    pub(super) fn start(
        launch: Launch,
        kernel: &mut AppKernel,
        renderer: &mut RasterTarget,
        stderr: &mut OutputPipe<impl Write>,
    ) -> Result<Self, Box<dyn Error>> {
        let (path, input) = match launch {
            Launch::Batch(path) => (Some(path), None),
            Launch::Stdin(path) => (path, Some(StdinCommands::open()?)),
        };
        let mut scripts = Self {
            root: None,
            input,
            eof_status: ExitCode::SUCCESS,
        };
        let root = path
            .as_deref()
            .map(|p| start_file(p, kernel, renderer))
            .transpose();
        scripts.track(root, stderr)?;
        Ok(scripts)
    }

    fn track(
        &mut self,
        root: Result<Option<TaskId>, Box<dyn Error>>,
        stderr: &mut OutputPipe<impl Write>,
    ) -> Result<(), Box<dyn Error>> {
        self.root = match root {
            Err(error) if self.input.is_some() => {
                stderr.line(error)?;
                self.eof_status = ExitCode::FAILURE;
                None
            }
            result => result?,
        };
        Ok(())
    }

    pub(super) fn advance(
        &mut self,
        kernel: &mut AppKernel,
        quit: bool,
        wait: Duration,
        stderr: &mut OutputPipe<impl Write>,
    ) -> Result<Option<ExitCode>, Box<dyn Error>> {
        if let Some(id) = self.root {
            self.track(pending_root(kernel, id), stderr)?;
        }
        if quit {
            return Ok(Some(ExitCode::SUCCESS));
        }
        // Spend the tick's wait budget once, sleeping here or waiting for stdin below.
        if self.root.is_some() {
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
            return Ok(None);
        }
        let Some(input) = &mut self.input else {
            return Ok(Some(ExitCode::SUCCESS));
        };
        match input.next(kernel.executor.registry(), wait)? {
            Input::Pending => {}
            Input::Eof => return Ok(Some(self.eof_status)),
            Input::Command { line, text } => {
                let root = kernel.start_pml_command("<stdin>", line, text);
                self.track(root.map(Some).map_err(Into::into), stderr)?;
            }
        }
        Ok(None)
    }
}

fn start_file(
    path: &Path,
    kernel: &mut AppKernel,
    renderer: &mut RasterTarget,
) -> Result<TaskId, Box<dyn Error>> {
    let command = format!("run {}", serde_json::to_string(path)?);
    let execution = kernel.execute_command(&command, false, Some(renderer), INITIAL_VIEWPORT)?;
    let &[root] = execution.task_ids.as_slice() else {
        return Err("run did not start a script task".into());
    };
    Ok(root)
}

fn pending_root(kernel: &AppKernel, id: TaskId) -> Result<Option<TaskId>, Box<dyn Error>> {
    match kernel.tasks.get(id)?.outcome.map(|outcome| outcome.status) {
        None => Ok(Some(id)),
        Some(TaskOutcomeStatus::Success { .. }) => Ok(None),
        Some(TaskOutcomeStatus::Failure { error }) => Err(error.into()),
        Some(TaskOutcomeStatus::Cancelled { reason }) => Err(reason.into()),
    }
}

#[test]
fn batch_reports_the_root_failure_when_quit_arrives_on_the_same_tick() {
    let dir = tempfile::tempdir().unwrap();
    let mut kernel = AppKernel::new();
    let mut renderer = RasterTarget::new(INITIAL_VIEWPORT);
    let mut stderr = OutputPipe::new(Vec::new(), false);
    let mut scripts = Scripts::start(
        Launch::Batch(dir.path().join("missing.pml")),
        &mut kernel,
        &mut renderer,
        &mut stderr,
    )
    .unwrap();
    kernel.process_async_tasks(Some(&mut renderer), INITIAL_VIEWPORT);

    let error = scripts
        .advance(&mut kernel, true, Duration::ZERO, &mut stderr)
        .unwrap_err();
    assert!(error.to_string().contains("script_read_failed"), "{error}");
}
