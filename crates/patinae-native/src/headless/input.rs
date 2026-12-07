use std::io::{self, BufRead};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::Duration;

use patinae_cmd::CommandRegistry;

pub(super) enum Input<'a> {
    Command { line: usize, text: &'a str },
    Pending,
    Eof,
}

pub(super) struct StdinCommands {
    lines: Receiver<io::Result<String>>,
    buffer: String,
    offset: usize,
    line: usize,
    needs_line: bool,
}

impl StdinCommands {
    pub(super) fn open() -> io::Result<Self> {
        // Bound read-ahead while the session is busy executing an earlier command.
        let (sender, lines) = mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("headless-stdin".into())
            .spawn(move || {
                for line in io::stdin().lock().lines() {
                    let failed = line.is_err();
                    if sender.send(line).is_err() || failed {
                        break;
                    }
                }
            })?;
        Ok(Self::from_lines(lines))
    }

    fn from_lines(lines: Receiver<io::Result<String>>) -> Self {
        Self {
            lines,
            buffer: String::new(),
            offset: 0,
            line: 1,
            needs_line: true,
        }
    }

    pub(super) fn next(
        &mut self,
        registry: &CommandRegistry,
        timeout: Duration,
    ) -> io::Result<Input<'_>> {
        if self.needs_line {
            match self.lines.recv_timeout(timeout) {
                Ok(line) => {
                    self.buffer.drain(..self.offset);
                    self.offset = 0;
                    self.buffer.push_str(&line?);
                    self.buffer.push('\n');
                }
                Err(RecvTimeoutError::Timeout) => return Ok(Input::Pending),
                Err(RecvTimeoutError::Disconnected) => {
                    return if self.offset == self.buffer.len() {
                        Ok(Input::Eof)
                    } else {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "stdin: line {}: incomplete command at end of stdin",
                                self.line
                            ),
                        ))
                    };
                }
            }
        }
        let remaining = &self.buffer[self.offset..];
        if let Some((text, rest)) = registry.split_terminated_command(remaining) {
            let line = self.line;
            let consumed = remaining.len() - rest.len();
            self.line += remaining[..consumed].matches('\n').count();
            self.offset += consumed;
            self.needs_line = rest.is_empty();
            if text.is_empty() {
                Ok(Input::Pending)
            } else {
                Ok(Input::Command { line, text })
            }
        } else {
            self.needs_line = true;
            Ok(Input::Pending)
        }
    }
}

#[test]
fn stdin_counts_physical_lines_across_commands_and_continuations() {
    let (sender, lines) = mpsc::channel();
    let mut input = StdinCommands::from_lines(lines);
    let registry = CommandRegistry::new();
    for line in ["# ignore; quit", "", "hello one; hello a\\", "b", "missing"] {
        sender.send(Ok(line.to_owned())).unwrap();
    }
    drop(sender);
    let mut commands = Vec::new();
    loop {
        match input.next(&registry, Duration::ZERO).unwrap() {
            Input::Command { line, text } => commands.push((line, text.to_owned())),
            Input::Pending => {}
            Input::Eof => break,
        }
    }
    assert_eq!(
        commands,
        [
            (3, "hello one".into()),
            (3, "hello a\\\nb".into()),
            (5, "missing".into())
        ]
    );
}
