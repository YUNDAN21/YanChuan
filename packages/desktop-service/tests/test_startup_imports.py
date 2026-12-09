import subprocess
import sys


def test_idle_service_does_not_load_models_but_initializes_numpy_on_main_thread(tmp_path):
    code = """
import importlib.abc
import sys
from pathlib import Path

blocked = {'onnxruntime', 'soundfile'}
class NoHeavyImports(importlib.abc.MetaPathFinder):
    def find_spec(self, fullname, path=None, target=None):
        if fullname.split('.')[0] in blocked:
            raise AssertionError('Idle service imported ' + fullname)
sys.meta_path.insert(0, NoHeavyImports())
from livecaptions_service import DesktopService
service = DesktopService(Path(sys.argv[1]))
try:
    assert service.snapshot()['state'] == 'idle'
    assert service.list_meetings() == []
    assert not any(asset['ready'] for asset in service.model_inventory()['assets'])
    assert service.runtime._recognizer is None
    assert service.runtime._vad is None
    assert service.runtime._endpoint is None
finally:
    service.close()
assert not blocked.intersection(sys.modules)
# On Windows, first importing NumPy's native extension from the devices worker can
# stall while the control thread blocks on stdin; retain main-thread initialization.
assert 'numpy' in sys.modules
"""
    result = subprocess.run(
        [sys.executable, "-c", code, str(tmp_path)],
        check=False,
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=30,
    )
    assert result.returncode == 0, result.stderr
