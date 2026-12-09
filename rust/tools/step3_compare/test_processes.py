"""Regression checks for Windows process attribution and shutdown deadlines."""

from contextlib import contextmanager
from pathlib import Path

import processes as monitor
import pytest
from processes import Children, ProcessIdentity, TrackedProcess

SECOND = monitor.FILETIME_SECOND


def child(pid, name, *, created=SECOND, parent=None):
    parent_pid = parent.identity.pid if parent else None
    return TrackedProcess(ProcessIdentity(pid, created), name, pid, parent_pid, parent)


def test_snapshot_parent_pid_cannot_claim_older_protected_process(monkeypatch):
    tracker = Children(Path.cwd(), "Rust")
    root = child(10, "yanchuan-backend.exe", created=3 * SECOND)
    tracker.owned[root.identity] = root
    tracker.baseline = set()
    older_process = ProcessIdentity(11, SECOND)
    actual_child = ProcessIdentity(12, 4 * SECOND)
    rows = {older_process: (10, "csrss.exe"), actual_child: (10, "worker.exe")}

    @contextmanager
    def inaccessible(pid, _access):
        assert pid == actual_child.pid
        yield None

    monkeypatch.setattr(monitor, "inventory", lambda: rows)
    monkeypatch.setattr(monitor, "open_process", inaccessible)
    monkeypatch.setattr(monitor, "exit_time", lambda _handle: 5 * SECOND)
    assert tracker.scan() == {root.identity: 5 * SECOND, actual_child: None}
    assert tracker.owned[actual_child].parent is root
    rows.clear()
    rows[ProcessIdentity(12, 6 * SECOND)] = (10, "unrelated.exe")
    assert tracker.scan() == {root.identity: 5 * SECOND, actual_child: 0}


def test_recycled_pid_cannot_supply_a_handle_for_the_old_identity(monkeypatch):
    tracker = Children(Path.cwd(), "Rust")
    root = child(10, "yanchuan-backend.exe")
    previous_identity = ProcessIdentity(11, 4 * SECOND)
    closed = []

    @contextmanager
    def open_replacement(pid, _access):
        try:
            yield pid
        finally:
            closed.append(pid)

    monkeypatch.setattr(monitor, "open_process", open_replacement)
    monkeypatch.setattr(monitor, "process_times", lambda _handle: (6 * SECOND, 0))
    old_process = tracker.track(previous_identity, "worker.exe", 10, root)
    assert old_process.identity == previous_identity
    assert old_process.handle is None
    assert closed == [11]


def test_werfault_baseline_uses_creation_time(monkeypatch):
    tracker = Children(Path.cwd(), "Rust")
    tracker.baseline = {ProcessIdentity(11, SECOND)}
    monkeypatch.setattr(
        monitor, "inventory", lambda: {ProcessIdentity(11, 2 * SECOND): (10, "werfault.exe")}
    )
    assert tracker.scan() == {}
    assert any("werfault.exe (PID 11)" in error for error in tracker.errors)


def test_windows_inventory_creation_time_matches_a_process_handle():
    import os

    if os.name != "nt":
        pytest.skip("Windows process inventory")
    with monitor.open_process(os.getpid(), monitor.QUERY_PROCESS) as handle:
        created, _ = monitor.process_times(handle)
    assert ProcessIdentity(os.getpid(), created) in monitor.inventory()


@pytest.mark.parametrize(
    ("name", "with_agent", "exits_after", "fails"),
    [
        ("conhost.exe", True, 2.9, False),
        ("conhost.exe", True, 3.0, False),
        ("conhost.exe", True, 3.01, True),
        ("conhost.exe", True, None, True),
        ("conhost.exe", False, None, True),
        ("worker.exe", True, None, True),
    ],
)
def test_only_agent_conhost_gets_a_three_second_exit_deadline(
    monkeypatch, name, with_agent, exits_after, fails
):
    tracker = Children(Path.cwd(), "Python")
    root = child(10, "python.exe")
    agent = child(11, "agy.exe", parent=root)
    target = child(12, name, parent=agent if with_agent else root)
    tracker.owned = {proc.identity: proc for proc in (root, agent, target)}

    now = [0.0]
    agent_ended = 10 * SECOND
    backend_ended = agent_ended + SECOND // 10
    killed = []
    termination_attempts = []

    def scan():
        target_ended = None
        if exits_after is not None:
            timestamp = agent_ended + round(exits_after * SECOND)
            if timestamp <= system_time():
                target_ended = timestamp
        if killed:
            target_ended = system_time()
        return {
            root.identity: backend_ended,
            agent.identity: agent_ended,
            target.identity: target_ended,
        }

    def system_time():
        return backend_ended + round(now[0] * SECOND)

    @contextmanager
    def open_process(pid, _access):
        termination_attempts.append(pid)
        yield pid

    def terminate(handle, _code):
        killed.append(handle)
        return True

    def sleep(seconds):
        now[0] += seconds

    monkeypatch.setattr(tracker, "scan", scan)
    monkeypatch.setattr(monitor, "monotonic", lambda: now[0])
    monkeypatch.setattr(monitor, "system_time", system_time)
    monkeypatch.setattr(monitor, "sleep", sleep)
    monkeypatch.setattr(monitor, "open_process", open_process)
    monkeypatch.setattr(monitor, "process_times", lambda _handle: (target.identity.created, 0))
    monkeypatch.setattr(monitor, "api", lambda *_args: terminate)
    tracker.monitor = type("Monitor", (), {"join": lambda self: None})()
    if fails:
        with pytest.raises(monitor.CheckError) as failure:
            tracker.__exit__()
        message = str(failure.value)
        assert f"[python] 后台退出后子进程超时：{name} (PID 12," in message
        assert ("agy.exe (PID 11)" in message) == with_agent
        assert "<- python.exe (PID 10)" in message
        assert bool(termination_attempts) == bool(killed) == (exits_after is None)
        if not with_agent or name != "conhost.exe":
            assert now[0] < 1
    else:
        tracker.__exit__()
        assert not termination_attempts
