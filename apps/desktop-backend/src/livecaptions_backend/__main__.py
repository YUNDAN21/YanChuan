"""Run a trusted parent/child JSON Lines channel; no listening socket."""

import argparse
import io
import json
import logging
import os
import queue
import sys
import threading
from pathlib import Path
from time import monotonic


def serve(input_stream, output_stream, root, *, service_factory=None):
    from livecaptions_service import DesktopService

    from .protocol import Router, json_default

    outgoing = queue.Queue()
    broken = threading.Event()
    service = None

    def write():
        try:
            while (message := outgoing.get()) is not None:
                output_stream.write(
                    json.dumps(message, default=json_default, ensure_ascii=False, allow_nan=False)
                    + "\n"
                )
                output_stream.flush()
        except (OSError, ValueError):
            broken.set()
            logging.getLogger(__name__).error("Protocol output closed; stopping capture")
            # Nobody can see or stop this session any more: end capture instead of recording
            # unseen, and keep consuming messages so they cannot pile up in memory.
            if service is not None:
                try:
                    service.stop()
                except Exception:  # noqa: BLE001 - draining below must still run
                    logging.getLogger(__name__).error("Stopping after output loss failed")
            while outgoing.get() is not None:
                pass

    writer = threading.Thread(target=write, name="protocol-writer", daemon=True)
    writer.start()

    def observe(event):
        if broken.is_set():
            return
        outgoing.put(
            {
                "type": "event",
                "seq": event.sequence,
                "session_id": event.session_id,
                "name": event.name,
                "payload": event.payload,
            }
        )

    service = (service_factory or DesktopService)(root, observer=observe)
    router = Router(service)

    def respond(request):
        try:
            result = router.dispatch(request["method"], request.get("params") or {})
            outgoing.put({"type": "response", "id": request["id"], "result": result})
        except Exception as exc:  # noqa: BLE001 - return safe errors at the transport boundary
            outgoing.put(
                {
                    "type": "response",
                    "id": request.get("id"),
                    "error": {
                        "code": getattr(exc, "code", "request_failed"),
                        "message": service._error(exc),
                    },
                }
            )

    closing = threading.Event()
    workers = []

    def query_queue(name):
        pending = queue.Queue()

        def consume():
            while (request := pending.get()) is not None:
                if closing.is_set():
                    return
                respond(request)

        worker = threading.Thread(target=consume, name=name, daemon=True)
        worker.start()
        workers.append((pending, worker))
        return pending

    try:
        devices = query_queue("devices")
        model_requests = query_queue("api-models")
        inventory = query_queue("model-inventory")
        for line in input_stream:
            if broken.is_set():
                break
            try:
                request = json.loads(line)
                if not isinstance(request, dict) or not isinstance(request.get("method"), str):
                    raise TypeError()
                if "id" not in request or not isinstance(request.get("params", {}), dict):
                    raise ValueError()
            except (ValueError, TypeError):
                outgoing.put(
                    {
                        "type": "response",
                        "id": None,
                        "error": {"code": "invalid_request", "message": "无效请求"},
                    }
                )
                continue
            if request["method"] == "devices.list":
                devices.put(request)
            elif request["method"] in {
                "profiles.models",
                "profiles.agent_version",
                "profiles.agent_catalog",
            }:
                model_requests.put(request)
            elif request["method"] == "models.list":
                inventory.put(request)
            else:
                respond(request)
            if request["method"] == "shutdown":
                break
    finally:
        closing.set()
        for pending, _ in workers:
            pending.put(None)
        service.close()
        deadline = monotonic() + 0.25
        for _, worker in workers:
            worker.join(max(0, deadline - monotonic()))
        outgoing.put(None)
        writer.join(5)


def main():
    if sys.platform == "win32":
        import multiprocessing

        pythonw = Path(sys.executable).with_name("pythonw.exe")
        if pythonw.exists():
            multiprocessing.set_executable(str(pythonw))
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument(
        "--native-library", type=Path, help="Override the bundled native runtime DLL"
    )
    parser.add_argument(
        "--device", default=None, help="Override saved device: vulkan, VulkanN or cpu"
    )
    parser.add_argument(
        "--verify-pcm", type=Path, help="Silent verification input; never opens devices"
    )
    args = parser.parse_args()
    # Preserve a dedicated pipe before redirecting even native dependency stdout to stderr.
    wire = io.TextIOWrapper(
        os.fdopen(os.dup(sys.stdout.fileno()), "wb"),
        encoding="utf-8",
        newline="\n",
        write_through=True,
    )
    os.dup2(sys.stderr.fileno(), sys.stdout.fileno())
    sys.stdout = sys.stderr
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
    logging.basicConfig(
        level=logging.INFO,
        stream=sys.stderr,
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    try:

        def factory(root, *, observer):
            from livecaptions_service import DesktopRuntime, DesktopService

            runtime = DesktopRuntime(root, library_path=args.native_library, device=args.device)
            if args.verify_pcm is not None:
                from .verification import service_from_pcm

                return service_from_pcm(root, args.verify_pcm, observer=observer, runtime=runtime)
            return DesktopService(root, runtime=runtime, observer=observer)

        serve(sys.stdin, wire, args.root.resolve(), service_factory=factory)
    finally:
        wire.close()


if __name__ == "__main__":
    main()
