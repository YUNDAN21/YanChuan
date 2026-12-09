import threading
import time

from livecaptions_service import DesktopService


def states(events):
    return [event.payload["state"] for event in events if event.name == "state"]


def test_stop_after_session_ends_never_reports_draining(tmp_path):
    events = []
    service = DesktopService(tmp_path, observer=events.append)
    try:
        service.active, service.state = True, "recording"
        stopper = threading.Thread(target=service.stop)
        # Hold the lock the session uses to finish, so stop() races with the end of the session.
        with service._lock:
            stopper.start()
            time.sleep(0.2)
            service.active = False
            service._state("ended")
        stopper.join(2)
        assert not stopper.is_alive()
        assert states(events) == ["ended"]
    finally:
        service.close()


def test_repeated_stop_reports_draining_once(tmp_path):
    events = []
    service = DesktopService(tmp_path, observer=events.append)
    try:
        service.active, service.state = True, "recording"
        service.stop()
        service.stop()
        assert states(events) == ["draining"]
    finally:
        service.active = False
        service.close()
