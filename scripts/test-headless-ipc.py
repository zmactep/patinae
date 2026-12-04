"""Exercise the persistent native host with its installed IPC and raytracer plugins."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
from tempfile import TemporaryDirectory
import time


def exchange(stream, request):
    stream.write(json.dumps(request).encode() + b"\n")
    response = json.loads(stream.readline())
    if "id" in request:
        assert response.get("id") == request["id"], (request, response)
    return response


def connect(path, process):
    deadline = time.monotonic() + 30
    while True:
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(10)
            try:
                client.connect(str(path))
                stream = client.makefile("rwb", buffering=0)
                hello = exchange(stream, {"type": "Hello", "client_id": "smoke", "protocol_version": 2})
                if hello["type"] == "Ok":
                    return stream
                stream.close()
            except (FileNotFoundError, ConnectionRefusedError):
                pass
        if process.poll() is not None or time.monotonic() > deadline:
            raise RuntimeError("IPC listener did not become ready")
        time.sleep(0.02)


def run(binary, work):
    path = work / "control.sock"
    env = dict(os.environ, PATINAE_CONFIG_DIR=str(work / "config"), PATINAE_IPC_SOCKET=str(path))
    env.pop("DISPLAY", None)
    env.pop("WAYLAND_DISPLAY", None)
    args = [binary, "--headless"]
    (work / "scene.xyz").write_text("2\nscene\nC -2 0 -2\nO 2 1 2\n")
    (work / "broken.pml").write_text("load missing.pdb\n")
    disabled = env.copy()
    disabled.pop("PATINAE_IPC_SOCKET")
    assert subprocess.run(args, cwd=work, env=disabled, timeout=30).returncode != 0
    invalid = dict(env, PATINAE_IPC_SOCKET=str(work / "absent" / "control.sock"))
    assert subprocess.run(args, cwd=work, env=invalid, timeout=30).returncode != 0
    with subprocess.Popen(args, cwd=work, env=env) as proc:
        try:
            with connect(path, proc) as stream:
                # An occupied listener must survive a second launch at the same path.
                assert subprocess.run(args, cwd=work, env=env, timeout=30).returncode != 0
                time.sleep(0.2)
                assert exchange(stream, {"type": "Ping", "id": 1})["type"] == "Pong"
                commands = ["load scene.xyz, sample", "show spheres, sample", "orient sample",
                            "ray 160, 120, 1", "png first.png", "run broken.pml"]
                for i, command in enumerate(commands, 2):
                    receipt = exchange(stream, {"type": "Execute", "id": i, "command": command})
                    assert "Ok" in receipt["result"], receipt
                task, = receipt["task_ids"]
            time.sleep(0.1)
            with connect(path, proc) as stream:
                state = exchange(stream, {"type": "WaitTask", "id": 10, "task_id": task, "timeout_ms": 5000})
                assert state["result"]["Ok"]["state"] == "failed", state
                assert "sample" in exchange(stream, {"type": "GetNames", "id": 11})["value"]
                # Queue theme and capture together, without a host tick between requests.
                commands = ["set opaque_background, 1", "set theme, light",
                            "png queued.png, 64, 48", "bg_color 0xFAF9F5",
                            "png explicit.png, 64, 48"]
                stream.write(b"".join(json.dumps({"type": "Execute", "id": i, "command": cmd,
                                                  "silent": True}).encode() + b"\n"
                                      for i, cmd in enumerate(commands, 40)))
                replies = [json.loads(stream.readline()) for _ in commands]
                assert sorted(r["id"] for r in replies) == list(range(40, 45))
                assert all("Ok" in r["result"] for r in replies), replies
                assert (work / "queued.png").read_bytes() == (work / "explicit.png").read_bytes()
                assert exchange(stream, {"type": "Quit"})["type"] == "Closing"
            assert proc.wait(timeout=10) == 0
            assert not path.exists()
        finally:
            if proc.poll() is None:
                proc.kill()


if __name__ == "__main__":
    with TemporaryDirectory(prefix="patinae-ipc-", dir="/tmp") as folder:
        run(str(Path(sys.argv[1]).resolve()), Path(folder))
