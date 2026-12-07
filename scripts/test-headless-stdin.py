"""Exercise a staged stdin CLI, including concurrent IPC clients on Unix."""

import json
import os
import signal
import socket
import subprocess
import sys
import tempfile
import time
from contextlib import contextmanager
from pathlib import Path


def wait_for(process, predicate):
    deadline = time.monotonic() + 10
    while not predicate():
        assert process.poll() is None, f"unexpected exit {process.returncode}"
        if time.monotonic() >= deadline:
            raise TimeoutError("timed out waiting for the headless session")
        time.sleep(0.01)


def send(connection, kind, **fields):
    connection.write(json.dumps({"type": kind, **fields}).encode() + b"\n")
    connection.flush()


def request(connection, kind, **fields):
    send(connection, kind, **fields)
    return json.loads(connection.readline())


@contextmanager
def client(path):
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(5)
        peer.connect(str(path))
        with peer.makefile("rwb") as connection:
            reply = request(connection, "Hello", client_id="stdin-test", protocol_version=2)
            assert reply["type"] == "Ok", reply
            yield connection


@contextmanager
def session(command, directory, *scripts, closed_output=None):
    endpoint = directory / "ipc.sock"
    stdout, stderr = directory / "stdout", directory / "stderr"
    with stdout.open("wb") as out, stderr.open("wb") as err:
        process = subprocess.Popen(
            [*command, "--stdin", *scripts], cwd=directory, stdin=subprocess.PIPE,
            stdout=out if closed_output is None else closed_output,
            stderr=err if closed_output is None else closed_output,
            env={**os.environ, "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
                 "PATINAE_IPC_SOCKET": str(endpoint)},
        )
        try:
            wait_for(process, endpoint.exists)
            yield process
            assert process.wait(timeout=10) == 0
            assert not endpoint.exists(), "plugin did not release its socket"
        except BaseException:
            print(stderr.read_text(), file=sys.stderr)
            raise
        finally:
            if process.poll() is None:
                process.kill()
            process.wait()
            process.stdin.close()


def check_clients(endpoint, expected):
    with client(endpoint) as connection:
        names = request(connection, "GetNames", id=1)["value"]
        assert names == expected, names
        reply = request(connection, "Execute", id=2, command="load atom.xyz, later")
        assert reply["result"] == {"Ok": None}, reply
    with client(endpoint) as connection:
        assert "later" in request(connection, "GetNames", id=3)["value"]


def check_pipe(command):
    with tempfile.TemporaryDirectory() as tmp:
        directory = Path(tmp)
        nested = directory / "nested"
        nested.mkdir()
        (nested / "child.pml").write_text("hello Child\n")
        (nested / "parent.pml").write_text("@ child.pml\nhello Parent\n")
        (directory / "startup.pml").write_text("hello Startup\n")
        environment = os.environ.copy()
        environment.pop("PATINAE_IPC_SOCKET", None)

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


def check_ipc(command):
    # Unix socket paths must also fit macOS's short sun_path field.
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        directory = Path(tmp)
        script = directory / "startup.pml"
        endpoint = directory / "ipc.sock"
        (directory / "atom.xyz").write_text("1\nhold fixture\nC 0 0 0\n")
        with session(command, directory) as process:
            # A partial input line must leave the session available to another client.
            process.stdin.write(b"hello Pipe")
            process.stdin.flush()
            check_clients(endpoint, [])
            process.stdin.write(b"Ready\n")
            process.stdin.flush()
            wait_for(process, lambda: "system, PipeReady!" in (directory / "stdout").read_text())
            with client(endpoint):
                process.stdin.close()
                assert process.wait(timeout=5) == 0

        for source, channel, marker in [
            (None, "stderr", "script_read_failed"),
            ("load atom.xyz, initial\nhello Ready\n", "stdout", "system, Ready!"),
            ("load atom.xyz, initial\nunknown_stdin_command\ndelete initial\n", "stderr", "unknown_stdin_command"),
        ]:
            if source:
                script.write_text(source)
            with session(command, directory, script) as process:
                wait_for(process, lambda: marker in (directory / channel).read_text())
                check_clients(endpoint, ["initial"] if source else [])
                with client(endpoint) as connection:
                    send(connection, "Execute", id=4, command="quit")

        # SIGTERM can arrive while the registration that bound the socket is in flight.
        with session(command, directory) as process:
            process.send_signal(signal.SIGTERM)

        # Keep a real asynchronous PML child pending for both shutdown and cancellation.
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            listener.listen()
            listener.settimeout(5)
            url = f"http://127.0.0.1:{listener.getsockname()[1]}/pending.xyz"
            with session(command, directory) as process:
                process.stdin.write(f"load {url}, remote\nsave fetched.xyz, remote".encode())
                process.stdin.close()
                peer, _ = listener.accept()
                with peer, peer.makefile("rb") as http:
                    peer.settimeout(5)
                    while http.readline() not in (b"\r\n", b""):
                        pass
                    with client(endpoint) as connection:
                        assert request(connection, "GetNames", id=1)["value"] == []
                    assert not (directory / "fetched.xyz").exists()
                    body = (directory / "atom.xyz").read_bytes()
                    peer.sendall(f"HTTP/1.1 200 OK\r\nContent-Length: {len(body)}\r\n\r\n".encode() + body)
            assert (directory / "fetched.xyz").read_text().splitlines()[0].strip() == "1"
            script.write_text(
                f"load atom.xyz, initial\nload {url}\n"
                "delete initial\n"
            )
            with session(command, directory, script) as process:
                peer, _ = listener.accept()
                with peer:
                    process.send_signal(signal.SIGTERM)
                    assert process.wait(timeout=5) == 0
            with session(command, directory, script) as process:
                peer, _ = listener.accept()
                with peer, client(endpoint) as connection:
                    page = request(connection, "ListTasks", id=1)["result"]["Ok"]
                    root = next(t for t in page["tasks"] if t["kind"] == "script")
                    reply = request(connection, "CancelTask", id=2, task_id=root["id"])
                    assert reply["result"] == {"Ok": "requested"}, reply
                    wait_for(process, lambda: "cancel" in (directory / "stderr").read_text().lower())
                check_clients(endpoint, ["initial"])
                process.send_signal(signal.SIGTERM)

        # A detached consumer can close either output pipe before the script runs.
        reader, writer = os.pipe()
        os.close(reader)
        with os.fdopen(writer, "wb") as broken:
            script.write_text("load atom.xyz, initial\nunknown_stdin_command\n")
            with session(command, directory, script, closed_output=broken) as process:
                with client(endpoint) as connection:
                    def script_failed():
                        page = request(connection, "ListTasks", id=1)["result"]["Ok"]
                        return any(t["kind"] == "script" and t["state"] == "failed" for t in page["tasks"])

                    wait_for(process, script_failed)
                    assert request(connection, "Quit")["type"] == "Closing"


if __name__ == "__main__":
    command = [str(Path(sys.argv[1]).resolve()), *sys.argv[2:]]
    check_pipe(command)
    if os.name == "posix":
        check_ipc(command)
    print("Headless stdin scenarios passed for", *sys.argv[1:])
