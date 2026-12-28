import pytest
from livecaptions_backend.protocol import Router
from livecaptions_meetings import MeetingStore
from livecaptions_meetings.recordings import MeetingRecording
from livecaptions_service import DesktopService


def test_recording_preview_and_confirm_through_router(tmp_path):
    store = MeetingStore.create(tmp_path / "data/meetings", "公开测试")
    writer = MeetingRecording(store.directory, lambda message: pytest.fail(message))
    writer.append_pcm(b"\0\0" * 160)
    writer.finish()
    path = writer.path
    store.close()
    service = DesktopService(tmp_path)
    router = Router(service)
    try:
        preview = router.dispatch("recordings.preview", {"mode": "none"})
        assert preview["deletion_count"] == 1 and preview["total_bytes"] == 364
        with pytest.raises(ValueError):
            router.dispatch("recordings.configure", {"mode": "none"})
        assert path.exists()
        result = router.dispatch(
            "recordings.configure", {"mode": "none", "confirmation": preview["token"]}
        )
        assert result["recording_retention"] == "none"
        assert not path.exists()
    finally:
        service.close()
