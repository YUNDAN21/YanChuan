import io
from threading import Event, Thread
from types import SimpleNamespace

import pytest
from livecaptions_service import DesktopService
from livecaptions_service import endpoint_assets as endpoint
from livecaptions_service import native_assets as native
from livecaptions_service.models import ModelManager, ModelSettings


def test_concurrent_partial_is_exclusive_and_preserves_existing(tmp_path, monkeypatch):
    target = tmp_path / "asset.gguf"
    partial = target.with_suffix(".gguf.download")
    partial.write_bytes(b"ab")

    def fetch(*args, **kwargs):
        with pytest.raises(RuntimeError, match="其他实例"):
            run()
        response = io.BytesIO(b"cd")
        response.status = 206
        response.headers = {"Content-Range": "bytes 2-3/4"}
        return response

    def run():
        return native.download_verified(
            "https://example.invalid/",
            target,
            4,
            lambda _: None,
            validate=lambda p: p.read_bytes() == b"abcd",
        )

    monkeypatch.setattr(native, "urlopen", fetch)
    assert run().read_bytes() == b"abcd"
    assert partial.read_bytes() == b"ab"
    with pytest.raises(ValueError, match="同名"):
        native.download_verified("unused", target, 4, lambda _: None, validate=lambda p: False)
    assert target.read_bytes() == b"abcd"
    folder = tmp_path / "endpoint"
    folder.mkdir()
    foreign = folder / "fixture.download"
    foreign.write_bytes(b"foreign")
    asset = SimpleNamespace(url="unused", filename="fixture.onnx", size=3)
    monkeypatch.setattr(endpoint, "validate_endpoint", lambda a, p: False)

    def fail(*args, **kwargs):
        raise OSError("synthetic")

    monkeypatch.setattr(endpoint, "urlopen", fail)
    with pytest.raises(OSError):
        endpoint.download_endpoint_asset(asset, tmp_path, None, None)
    assert foreign.read_bytes() == b"foreign"
    (folder / "fixture.onnx").write_bytes(b"existing")
    with pytest.raises(ValueError, match="同名"):
        endpoint.download_endpoint_asset(asset, tmp_path, None, None)
    assert (folder / "fixture.onnx").read_bytes() == b"existing"


def test_save_and_inventory_have_one_generation(tmp_path):
    entered, release = Event(), Event()

    def configure(settings):
        entered.set()
        assert release.wait(5)

    runtime = SimpleNamespace(device="cpu", configure_models=configure, close=lambda: None)
    service = DesktopService(tmp_path, runtime=runtime)
    try:
        assert service.model_inventory()["settings"]["device"] == "cpu"
        service.models.state = {"state": "completed", "message": "old"}
        path = service.models.path
        path.parent.mkdir(exist_ok=True, parents=True)
        other = path.with_suffix(".tmp")
        other.write_bytes(b"other")
        task = Thread(
            target=lambda: service.configure_models(
                "qwen-1.7b", device="Vulkan1", directory=str(tmp_path / "new")
            )
        )
        task.start()
        assert entered.wait(5)
        inv = service.model_inventory()
        assert (
            inv["settings"]["device"] == "Vulkan1"
            and inv["settings"]["selected_model"] == "qwen-1.7b"
        )
        assert inv["download"]["state"] == "idle"
        assert other.read_bytes() == b"other"
        assert ModelSettings.load(path).device == "Vulkan1"
    finally:
        release.set()
        task.join(5)
        service.close()


def test_cancel_is_bound_to_download_generation(tmp_path, monkeypatch):
    import queue

    from livecaptions_service import models

    processes = []

    class Process:
        alive = True

        def start(self):
            pass

        def join(self, timeout):
            pass

        def is_alive(self):
            return self.alive

        def terminate(self):
            self.alive = False

    def process(**kwargs):
        result = Process()
        processes.append(result)
        return result

    class Output(queue.Queue):
        def close(self):
            pass

    monkeypatch.setattr(
        models.multiprocessing,
        "get_context",
        lambda _: SimpleNamespace(Queue=Output, Process=process),
    )
    manager = ModelManager(tmp_path)
    first = manager.start()
    assert first["target"] == "recognition"
    manager.cancel("recognition", first["generation"])
    second = manager.start()
    for target, generation in [
        ("speakers", second["generation"]),
        ("recognition", first["generation"]),
    ]:
        with pytest.raises(RuntimeError):
            manager.cancel(target, generation)
        assert processes[-1].alive
    manager.cancel("recognition", second["generation"])
    assert not processes[-1].alive and manager.state["generation"] == second["generation"]
    with pytest.raises(RuntimeError):
        manager.cancel("recognition", second["generation"])
    manager._thread.join(2)
