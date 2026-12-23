"""Exercise hello commands through a staged stdin CLI."""

import os
import subprocess
import sys
import tempfile
from pathlib import Path


def check_pipe(command):
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        nested = directory / "nested"
        nested.mkdir()
        (nested / "child.pml").write_text("hello Child\n")
        (nested / "parent.pml").write_text("@ child.pml\nhello Parent\n")
        (directory / "startup.pml").write_text("hello Startup\n")
        environment = os.environ.copy()

        def run(data, *scripts, expected=0):
            result = subprocess.run(
                [*command, "--stdin", *scripts], input=data, cwd=tmp,
                capture_output=True, timeout=10,
                env=environment,
            )
            assert result.returncode == expected, (result.returncode, result.stderr)
            return result.stdout.decode(), result.stderr.decode()

        run(b"")
        output, _ = run(
            b'# ignored; quit\r\n\r\n@ nested/parent.pml; hello "Quoted;Value"\r\n'
            b'hello Conti\\\r\nnued\r\nhello Last',
            "startup.pml",
        )
        greetings = [line.split("system, ")[1] for line in output.splitlines() if "system, " in line]
        assert greetings == ["Startup!", "Child!", "Parent!", "Quoted;Value!", "Continued!", "Last!"], greetings
        output, error = run(b"\n# comment\nunknown_stdin_command ); hello Recovered\n", expected=1)
        assert "<stdin>: line 3" in error and "unknown_stdin_command" in error
        assert "system, Recovered!" in output
        output, error = run(b"hello Recovered\n", "missing.pml", expected=1)
        assert "script_read_failed" in error and "system, Recovered!" in output
        output, error = run(b"unknown_stdin_command\nexit; hello Unreachable\n")
        assert "unknown_stdin_command" in error and "Unreachable" not in output
        _, error = run(b'hello "unfinished', expected=1)
        assert "incomplete command" in error
        run(b"\xff\n", expected=1)


if __name__ == "__main__":
    command = [str(Path(sys.argv[1]).resolve()), *sys.argv[2:]]
    check_pipe(command)
    print("hello stdin scenarios passed for", *sys.argv[1:])
