import asyncio
import json
import os
import sys


def test_saved_device_survives_real_process_restart_and_cli_override(tmp_path):
    async def request(method, params, *extra):
        process = await asyncio.create_subprocess_exec(
            sys.executable,
            "-u",
            "-m",
            "livecaptions_backend",
            "--root",
            str(tmp_path),
            *extra,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            env={**os.environ, "PYTHONUTF8": "1"},
        )
        events = []

        async def call(identifier, method, params):
            payload = {"id": identifier, "method": method, "params": params}
            process.stdin.write((json.dumps(payload) + "\n").encode())
            await process.stdin.drain()
            while line := await process.stdout.readline():
                message = json.loads(line)
                if message["type"] == "event":
                    events.append(message["name"])
                    continue
                assert message["id"] == identifier, message
                assert "error" not in message, message
                return message["result"]
            raise AssertionError(f"Backend closed before replying to {method}")

        try:
            async with asyncio.timeout(30):
                # models.list is queued. Shutdown may discard queries that have not started.
                result = await call(1, method, params)
                assert (await call(2, "shutdown", {}))["closed"]
                assert await process.wait() == 0
                return result["settings"]["device"], events
        finally:
            process.stdin.close()
            if process.returncode is None:
                process.kill()
                await process.wait()

    device, events = asyncio.run(
        request("models.configure", {"selected_model": "qwen-0.6b", "device": "cpu"})
    )
    assert device == "cpu"
    assert "models.configured" in events

    def saved_device(*extra):
        device, _ = asyncio.run(request("models.list", {}, *extra))
        return device

    assert saved_device() == "cpu"
    assert saved_device("--device", "vulkan") == "vulkan"
    # Session override alone never replaces the saved preference.
    assert saved_device() == "cpu"
