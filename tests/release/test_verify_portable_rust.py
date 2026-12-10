import importlib.util
import io
import json
import os
import shutil
import stat
import subprocess
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock

import pytest

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location(
    "verify_portable_rust", ROOT / "scripts/verify_portable_rust.py"
)
verify = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(verify)
MEASURE = ROOT / "work/rust/step4/measure_release.ps1"


def test_backend_environment_is_a_windows_allowlist(tmp_path):
    junk = {
        "path": str(tmp_path / "Python"),
        "LC_ORT_DLL": "override.dll",
        "lc_native_dir": "other-dlls",
        "Yanchuan_Backend": "other.exe",
        "YANCHUAN_STARTUP_TRACE": "old-trace.jsonl",
        "PYTHONPATH": "host-packages",
        "PYTHONHOME": "host-python",
        "VIRTUAL_ENV": "host-venv",
        "VULKAN_SDK": "host-sdk",
        "CUDA_PATH": "host-cuda",
        "HTTP_PROXY": "host-proxy",
        "LocalAppData": "host-profile",
        "AppData": "host-profile",
    }
    windows = tmp_path / "Windows"
    isolated = tmp_path / "run"
    env = verify.clean_environment({**junk, "SystemRoot": str(windows)}, isolated)
    assert env["PATH"].split(os.pathsep) == [str(windows / "System32"), str(windows)]
    assert set(env).isdisjoint({key.upper() for key in junk} - {"LOCALAPPDATA", "APPDATA", "PATH"})
    for key in ("LOCALAPPDATA", "APPDATA", "USERPROFILE", "TMP", "TEMP"):
        assert Path(env[key]).is_relative_to(isolated)


def test_guard_requires_a_child_and_rejects_escape(tmp_path):
    root = tmp_path / "step4"
    root.mkdir()
    assert verify.guarded_child(root / "runs/result", root) == root / "runs/result"
    for invalid in (root, root / "../outside", tmp_path / "step4-lookalike/run"):
        with pytest.raises(ValueError, match="must be below"):
            verify.guarded_child(invalid, root)


def test_guard_rejects_a_reparse_point(tmp_path, monkeypatch):
    root = tmp_path / "step4"
    root.mkdir()
    redirect = root / "redirect"
    redirect.mkdir()
    lstat = Path.lstat

    def reparse(path):
        if path == redirect:
            return SimpleNamespace(
                st_mode=stat.S_IFDIR, st_file_attributes=stat.FILE_ATTRIBUTE_REPARSE_POINT
            )
        return lstat(path)

    monkeypatch.setattr(Path, "lstat", reparse)
    with pytest.raises(ValueError, match="Linked path"):
        verify.guarded_child(redirect / "run", root)


@pytest.fixture
def inputs(tmp_path, monkeypatch):
    step = tmp_path / "work/step4"
    package = step / "relocated package"
    models = tmp_path / "model store"
    samples = tmp_path / "data/samples"
    for item in (*verify.RUNTIME_DLLS, verify.BACKEND):
        file = package / item
        file.parent.mkdir(parents=True, exist_ok=True)
        file.touch()
    models.mkdir()
    samples.mkdir(parents=True)
    audio = samples / "public.wav"
    audio.touch()
    monkeypatch.setattr(verify, "ROOT", tmp_path)
    monkeypatch.setattr(verify, "STEP4", step)
    monkeypatch.setattr(verify, "PUBLIC_SAMPLES", samples)
    return SimpleNamespace(
        package=package,
        model_store=models,
        audio=audio,
        data_root=step / "runs/data",
        report=step / "runs/data/report.json",
        device="vulkan",
    )


def test_verify_uses_fresh_paths_and_writes_verdict(inputs, monkeypatch):
    execute = MagicMock(return_value={"success": True, "entries": 1})
    monkeypatch.setattr(verify, "verify", execute)
    verify.run(inputs)
    execute.assert_called_once_with(
        inputs.package, inputs.data_root, inputs.model_store, inputs.audio, "vulkan"
    )
    assert json.loads(inputs.report.read_text("utf-8")) == {"success": True, "entries": 1}
    with pytest.raises(FileExistsError):
        verify.run(inputs)


@pytest.mark.parametrize("unsafe", ["data_root", "audio", "package", "report"])
def test_verify_rejects_unsafe_inputs_before_launch(inputs, monkeypatch, tmp_path, unsafe):
    outside = tmp_path / "outside"
    outside.mkdir()
    setattr(inputs, unsafe, outside)
    execute = MagicMock()
    monkeypatch.setattr(verify, "verify", execute)
    with pytest.raises(ValueError):
        verify.run(inputs)
    execute.assert_not_called()


def test_dll_check_requires_both_exact_package_locations(inputs):
    modules = [inputs.package / relative for relative in verify.RUNTIME_DLLS]
    assert verify.check_runtime_modules(inputs.package, modules) == sorted(
        relative.as_posix() for relative in verify.RUNTIME_DLLS
    )
    incorrect = inputs.model_store / "onnxruntime.dll"
    incorrect.touch()
    with pytest.raises(RuntimeError, match="both runtime DLLs"):
        verify.check_runtime_modules(inputs.package, [modules[0], incorrect])
    with pytest.raises(RuntimeError, match="both runtime DLLs"):
        verify.check_runtime_modules(inputs.package, [*modules, incorrect])
    with pytest.raises(RuntimeError, match="Python runtime"):
        verify.check_runtime_modules(inputs.package, [*modules, Path("python312.dll")])


def test_model_assets_inside_package_are_rejected_before_launch(inputs, monkeypatch):
    (inputs.package / "backend/model.onnx").touch()
    execute = MagicMock()
    monkeypatch.setattr(verify, "verify", execute)
    with pytest.raises(ValueError, match="payload contains a model"):
        verify.run(inputs)
    execute.assert_not_called()


def test_pcm_verification_uses_a_meeting_and_never_requests_downloads(inputs):
    class StubProtocol:
        def __init__(self):
            self.methods = []

        def call(self, method, **params):
            self.methods.append(method)
            if method == "models.configure":
                assert params["directory"] == str(inputs.model_store)
                assert params["device"] == "vulkan"
            if method == "session.start":
                assert params["mode"] == "meeting"
                assert "file" not in params
            return responses[method]

        def finish(self, session_id):
            assert session_id == "expected"

    responses = {
        "hello": {"protocol": 1, "configuration": {"api_key": "", "model": ""}},
        "meetings.list": [],
        "models.list": {"assets": [{"id": "silero", "ready": False}]},
        "models.configure": {
            "assets": [
                {"id": model, "ready": True, "path": str(inputs.model_store / model)}
                for model in verify.REQUIRED_MODELS
            ]
        },
        "schedule.set": True,
        "captions.configure": True,
        "session.start": {"session_id": "expected"},
        "snapshot": {"state": "ended", "meeting": {"entries": [{"text": "speech"}]}},
    }
    protocol = StubProtocol()
    assert verify.verify_session(protocol, inputs.model_store, "vulkan") == 1
    assert protocol.methods == list(responses)
    responses["models.configure"]["assets"].pop()
    with pytest.raises(RuntimeError, match="missing ready assets"):
        verify.verify_session(protocol, inputs.model_store, "vulkan")


def test_protocol_handles_early_session_events_and_rejects_broken_stdout():
    stream = io.StringIO(
        '{"type":"event","name":"finished","session_id":"s1"}\n'
        '{"type":"response","id":1,"result":{"session_id":"s1"}}\n'
        "not a protocol record\n"
    )
    process = SimpleNamespace(stdin=io.StringIO(), stdout=stream)
    session = verify.Protocol(process)
    assert session.call("session.start") == {"session_id": "s1"}
    session.finish("s1")
    with pytest.raises(RuntimeError, match="Invalid stdout"):
        session.check_stdout_closed()


@pytest.mark.parametrize("remaining", [0, 1])
def test_shutdown_exit_and_process_tree_verdict(tmp_path, inputs, monkeypatch, remaining):
    inputs.data_root.mkdir(parents=True)
    process = MagicMock(pid=231, stdin=io.StringIO(), stdout=io.StringIO())
    process.wait.return_value = process.poll.return_value = 0
    job = MagicMock()
    job.__enter__.return_value = job
    job.active_processes.return_value = remaining
    protocol = MagicMock()
    protocol.call.return_value = {"closed": True}
    launch = MagicMock(return_value=process)
    monkeypatch.setattr(verify.subprocess, "Popen", launch)
    monkeypatch.setattr(verify.subprocess, "CREATE_NO_WINDOW", 0x08000000, raising=False)
    monkeypatch.setattr(verify, "ProcessJob", lambda: job)
    monkeypatch.setattr(verify, "Protocol", lambda _: protocol)
    monkeypatch.setattr(verify, "verify_session", lambda *args: 2)
    monkeypatch.setattr(
        verify,
        "loaded_modules",
        lambda *args: [inputs.package / relative for relative in verify.RUNTIME_DLLS],
    )
    monkeypatch.setenv("SYSTEMROOT", str(tmp_path / "Windows"))
    if remaining:
        with pytest.raises(RuntimeError, match="did not exit cleanly"):
            verify.verify(
                inputs.package, inputs.data_root, inputs.model_store, inputs.audio, "vulkan"
            )
    else:
        verdict = verify.verify(
            inputs.package, inputs.data_root, inputs.model_store, inputs.audio, "vulkan"
        )
        assert verdict["remaining_processes"] == verdict["backend_exit_code"] == 0
        protocol.check_stdout_closed.assert_called_once()
    job.attach.assert_called_once_with(231)
    job.terminate.assert_called_once()
    protocol.call.assert_called_once_with("shutdown")
    assert launch.call_args.args[0] == [
        str(inputs.package / verify.BACKEND),
        "--root",
        str(inputs.data_root),
        "--verify-pcm",
        str(inputs.audio),
    ]


def run_powershell(script, tmp_path):
    if not MEASURE.is_file():
        pytest.skip("Local step4 measurement script is not part of the public checkout")
    executable = shutil.which("powershell.exe")
    if not executable:
        pytest.skip("Windows PowerShell is required for step4 measurement")
    fixture = tmp_path / "check.ps1"
    fixture.write_text(
        "[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n" + script, "utf-8-sig"
    )
    env = {**os.environ, "LC_S41C_TEST_SCRIPT": str(MEASURE), "LC_S41C_TEST_TMP": str(tmp_path)}
    result = subprocess.run(
        [executable, "-NoProfile", "-NonInteractive", "-File", str(fixture)],
        capture_output=True,
        encoding="utf-8",
        errors="replace",
        env=env,
        timeout=30,
        check=False,
    )
    assert result.returncode == 0, result.stderr
    return result.stdout


def test_powershell_51_parser(tmp_path):
    run_powershell(
        r"""
        $tokens = $null
        $errors = $null
        $null = [System.Management.Automation.Language.Parser]::ParseFile(
            $env:LC_S41C_TEST_SCRIPT, [ref]$tokens, [ref]$errors)
        if ($errors) { $errors | ForEach-Object { Write-Error $_.Message }; exit 1 }
        if ($PSVersionTable.PSVersion.Major -ne 5 -or $PSVersionTable.PSVersion.Minor -ne 1) {
            throw 'Expected the Windows PowerShell 5.1 parser.'
        }
        . $env:LC_S41C_TEST_SCRIPT
        Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
        $unavailable = [Diagnostics.Process]::new()
        try {
            if (Get-MeetingButton $unavailable) { throw 'Unexpected button in an unavailable window.' }
        } finally {
            $unavailable.Dispose()
        }
        """,
        tmp_path,
    )


def test_powershell_path_and_trace_guard(tmp_path):
    summary = run_powershell(
        r"""
        . $env:LC_S41C_TEST_SCRIPT
        $root = Join-Path $env:LC_S41C_TEST_TMP 'step4'
        $valid = Get-SafeChild (Join-Path $root 'run/data-root') $root
        $rejected = 0
        foreach ($path in @($root, (Join-Path $root '../outside'), ($root + '-other\run'))) {
            try { $null = Get-SafeChild $path $root } catch { $rejected++ }
        }
        $trace = Join-Path $env:LC_S41C_TEST_TMP 'trace.jsonl'
        $rows = @(
            '{"pid":7,"stage":"window_activated","seconds":0.2}',
            '{"pid":71,"stage":"meetings_ready","seconds":0.1}',
            '{"pid":7,"stage":"first_caption","seconds":2.5}',
            ' ',
            '{"pid":7,"stage":"first_caption","seconds":3}',
            '{"pid":7,"stage":"partially_written"'
        )
        [IO.File]::WriteAllText($trace, ($rows -join [Environment]::NewLine), $Utf8)
        @{ valid = $valid; rejected = $rejected; trace = Read-StartupTrace $trace 7 } |
            ConvertTo-Json -Depth 5
        """,
        tmp_path,
    )
    result = json.loads(summary)
    assert Path(result["valid"]) == tmp_path / "step4/run/data-root"
    assert result["rejected"] == 3
    assert result["trace"] == {"window_activated": 200, "first_caption": 2500}


def test_powershell_resources_and_run_medians(tmp_path):
    summary = run_powershell(
        r"""
        . $env:LC_S41C_TEST_SCRIPT
        function Get-CimInstance($ClassName, $Filter) {
            if ($ClassName -like '*GPU*') {
                if ($gpuMissing) { throw 'provider unavailable' }
                @{ Name = 'pid_100_a'; DedicatedUsage = 5 }
                @{ Name = 'pid_100_b'; DedicatedUsage = 6 }
                @{ Name = 'pid_1000_a'; DedicatedUsage = 999 }
            } else {
                @{ IDProcess = 100; WorkingSetPrivate = 10; PrivateBytes = 30 }
                @{ IDProcess = 200; WorkingSetPrivate = 20; PrivateBytes = 40 }
            }
        }
        function Get-Counter { throw 'performance counter unavailable' }
        $gpuMissing = $false
        $samples = @(Get-ProcessResources 100 200 'meeting')
        $stats = @(Measure-ResourceSamples $samples)
        $gpuMissing = $true
        $missing = @(Measure-ResourceSamples @(Get-ProcessResources 100 200 'meeting'))
        $fixtureRuns = @(
            @{ temperature = 'cold'; scenario = 'Meeting'; variant = 'Rust';
               trace_ms = @{ first_caption = 80 }; resource_statistics = $stats },
            @{ temperature = 'warm'; scenario = 'Meeting'; variant = 'Python';
               trace_ms = @{ first_caption = 10 }; resource_statistics = @() },
            @{ temperature = 'cold'; scenario = 'Meeting'; variant = 'Rust';
               trace_ms = @{ first_caption = 40 }; resource_statistics = $missing },
            @{ temperature = 'warm'; scenario = 'Meeting'; variant = 'Rust';
               trace_ms = @{ first_caption = 20 }; resource_statistics = $stats }
        )
        $restored = Convert-ReportRow (ConvertTo-Json -InputObject $fixtureRuns -Depth 15 | ConvertFrom-Json)
        @{ samples = $samples; summary = @(Get-Comparison $restored);
           odd = Get-Median @(2, 0, 8); empty = Get-Median @() } | ConvertTo-Json -Depth 15
        """,
        tmp_path,
    )
    result = json.loads(summary)
    frontend, backend, total = result["samples"]
    assert frontend["dedicated_gpu_bytes"] == 11
    assert backend["dedicated_gpu_bytes"] == 0
    assert total["dedicated_gpu_bytes"] == 11
    assert total["private_working_set_bytes"] == 30
    assert total["commit_bytes"] == 70
    assert result["odd"] == 2
    assert result["empty"] is None
    groups = {(row["temperature"], row["variant"]): row for row in result["summary"]}
    cold = groups["cold", "Rust"]
    assert cold["trace_ms"]["first_caption"] == {"n": 2, "median": 60, "peak": 80}
    assert groups["warm", "Rust"]["trace_ms"]["first_caption"]["median"] == 20
    assert groups["warm", "Python"]["trace_ms"]["first_caption"]["median"] == 10
    resource = next(row for row in cold["resources"] if row["component"] == "total")
    assert resource["dedicated_gpu_bytes"]["run_medians"] == {"n": 1, "median": 11, "peak": 11}


def test_powershell_gpu_fallback_and_empty_counters(tmp_path):
    summary = run_powershell(
        r"""
        . $env:LC_S41C_TEST_SCRIPT
        function Get-CimInstance($ClassName, $Filter) {
            if ($ClassName -like '*GPU*') { return @() }
            @{ IDProcess = 100; WorkingSetPrivate = 10; PrivateBytes = 30 }
            @{ IDProcess = 200; WorkingSetPrivate = 20; PrivateBytes = 40 }
        }
        function Get-Counter($Counter) {
            if ($Counter -ne '\GPU Process Memory(*)\Dedicated Usage') { throw 'Unexpected counter' }
            $calls.Add($Counter)
            if ($counterMode -eq 'absent') { return }
            if ($counterMode -eq 'empty') { return @{ CounterSamples = @() } }
            return @{ CounterSamples = @(
                @{ InstanceName = 'pid_100_a'; CookedValue = 12 },
                @{ InstanceName = 'pid_200_a'; CookedValue = 8 }
            ) }
        }
        $calls = New-Object 'Collections.Generic.List[string]'
        $counterMode = 'available'
        $fallback = @(Get-ProcessResources 100 200 'meeting')
        $counterMode = 'empty'
        $empty = @(Get-ProcessResources 100 200 'meeting')
        $counterMode = 'absent'
        $absent = @(Get-ProcessResources 100 200 'meeting')
        $stats = @(Measure-ResourceSamples $empty)
        $run = @{ temperature = 'warm'; scenario = 'Meeting'; variant = 'Python'
                  trace_ms = @{}; resource_statistics = $stats }
        @{ calls = $calls.Count; fallback = $fallback; empty = $empty; absent = $absent
           stats = $stats; comparison = (Get-Comparison @($run)) } | ConvertTo-Json -Depth 15
        """,
        tmp_path,
    )
    result = json.loads(summary)
    assert result["calls"] == 3
    assert [row["dedicated_gpu_bytes"] for row in result["fallback"]] == [12, 8, 20]
    for key in ("empty", "absent"):
        assert [row["dedicated_gpu_bytes"] for row in result[key]] == [None, None, None]
    for row in result["stats"]:
        assert row["dedicated_gpu_bytes"] == {
            "n": 0,
            "median": None,
            "peak": None,
            "status": "无数据",
        }
    for row in result["comparison"]["resources"]:
        gpu = row["dedicated_gpu_bytes"]
        assert gpu["status"] == "无数据"
        assert gpu["run_medians"] == gpu["run_peaks"] == {"n": 0, "median": None, "peak": None}


def test_powershell_meeting_state_retries_unreadable_or_partial_file(tmp_path):
    summary = run_powershell(
        r"""
        . $env:LC_S41C_TEST_SCRIPT
        $root = $env:LC_S41C_TEST_TMP
        $directory = Join-Path $root 'data/meetings/current'
        [void][IO.Directory]::CreateDirectory($directory)
        $file = Join-Path $directory 'meeting.json'
        $missing = Get-MeetingState $root
        [IO.File]::WriteAllText($file, '{"status":', $Utf8)
        $partial = Get-MeetingState $root
        Write-JsonFile $file @{ status = 'recording' }
        $lock = [IO.File]::Open($file, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::None)
        try { $locked = Get-MeetingState $root } finally { $lock.Dispose() }
        @{ missing = $missing; partial = $partial; locked = $locked; next = Get-MeetingState $root } |
            ConvertTo-Json
        """,
        tmp_path,
    )
    assert json.loads(summary) == {
        "missing": None,
        "partial": None,
        "locked": None,
        "next": "recording",
    }


@pytest.mark.parametrize("wait_seconds", [0, 23])
def test_powershell_meeting_samples_reordered_trace_and_optional_reload(tmp_path, wait_seconds):
    summary = run_powershell(
        r"""
        . $env:LC_S41C_TEST_SCRIPT
        $root = $env:LC_S41C_TEST_TMP
        $startTrace = Join-Path $root 'data/desktop/startup.jsonl'
        $log = Join-Path $root 'data/desktop-backend/stderr.log'
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($startTrace))
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($log))
        [IO.File]::WriteAllLines($startTrace, @(
            '','  ','{"state":"completed","attempt":"first","stage":"startup_total"}',
            '{"attempt":"first","stage":"native_model_validate","state":"completed"}',
            'null','{}','{"incomplete":'
        ), $Utf8)
        $fixture = @{ states = @('recording', 'recording', 'ended'); poll = 0; invoked = 0
                      waits = (New-Object 'Collections.Generic.List[int]') }
        function Get-MeetingState($Root) {
            $state = $fixture.states[$fixture.poll]
            $fixture.poll++
            $state
        }
        function Wait-For($Process, $Condition, $Seconds, $Stage) {
            $result = & $Condition
            if (-not $result) { throw "Missing $Stage" }
            $result
        }
        function Get-MeetingButton($Window) {
            $button = [pscustomobject]@{}
            Add-Member -InputObject $button -MemberType ScriptMethod -Name Invoke -Value {
                $fixture.invoked++
                if ($fixture.invoked -eq 2) {
                    [IO.File]::AppendAllLines($startTrace, [string[]]@(
                        '', '{"state":"completed","attempt":"second","stage":"native_model_validate"}'
                    ), $Utf8)
                    [IO.File]::WriteAllLines($log, @(
                        'session ended mode=meeting result=completed',
                        'session ended mode=meeting result=completed'
                    ), $Utf8)
                }
            }
            $button
        }
        function Read-StartupTrace($Path, $ProcessId) { @{ first_caption = 20000 } }
        function Start-Sleep($Seconds, $Milliseconds) {
            if ($Seconds) { $fixture.waits.Add($Seconds) }
        }
        function Get-ProcessResources($FrontendId, $BackendId, $Phase) { @{ phase = $Phase } }
        function Get-SettledSamples($Window, $Backend, $Phase) { @{ phase = $Phase } }
        $window = @{ Id = 100; HasExited = $false; StartTime = [DateTime]::UtcNow.AddSeconds(-1) }
        $backend = @{ Id = 200; HasExited = $false }
        $measurement = Get-MeetingSamples $window $backend $root 'unused' $true WAIT_SECONDS
        @{ waits = $fixture.waits.ToArray(); invoked = $fixture.invoked
           phases = @($measurement.Samples | ForEach-Object { $_.phase }) } | ConvertTo-Json
        """.replace("WAIT_SECONDS", str(wait_seconds)),
        tmp_path,
    )
    result = json.loads(summary)
    phases = ["meeting", "ended_models_loaded"]
    if wait_seconds:
        assert result == {
            "waits": [5, 10, 10, 3],
            "invoked": 2,
            "phases": [*phases, "after_idle_unload"],
        }
    else:
        assert result == {"waits": [5], "invoked": 1, "phases": phases}


def test_powershell_comparison_orchestrates_runs_without_launching_app(tmp_path):
    summary = run_powershell(
        r"""
        . $env:LC_S41C_TEST_SCRIPT
        $Step4 = Join-Path $env:LC_S41C_TEST_TMP 'step4'
        $Repo = $env:LC_S41C_TEST_TMP
        $RustPackage = Join-Path $Step4 'rust-payload'
        $PythonPackage = Join-Path $Step4 'py-payload'
        foreach ($variant in 'Python', 'Rust') {
            $package = if ($variant -eq 'Python') { $PythonPackage } else { $RustPackage }
            $exe = if ($variant -eq 'Python') { 'backend/python/python.exe' }
                   else { 'backend/yanchuan-backend.exe' }
            $native = 'backend/native/crispasr.dll'
            foreach ($file in @($exe, $native, 'YanChuan.exe')) {
                $path = Join-Path $package $file
                [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
                [IO.File]::WriteAllText($path, 'mock PE')
            }
            Write-JsonFile (Join-Path $package 'yanchuan.runtime.json') @{
                backend = $exe; native_runtime = $native; version = '0.3.0'
            }
        }
        $script:now = [DateTime]::UtcNow
        function Get-CimInstance($ClassName) { @{ LastBootUpTime = $script:now } }
        $order = New-Object 'Collections.Generic.List[string]'
        function Invoke-Measurement($Payload, $Root, $Temperature, $Warmup, $MeasureIdleUnload) {
            $order.Add("$($Payload.Variant)/$Temperature/$Warmup/$MeasureIdleUnload")
            [void][IO.Directory]::CreateDirectory($Root)
            @{ variant = $Payload.Variant; temperature = $Temperature;
               scenario = $Scenario; boot = $Boot; root = $Root;
               trace_ms = @{ window_activated = 1 }; resource_statistics = @() }
        }
        $Runs = 2
        $DataRoot = Join-Path $Step4 'warm'
        $warmPath = Invoke-ReleaseComparison
        $startupOrder = $order.ToArray()
        $order.Clear()
        $Scenario = 'Meeting'
        $ModelStore = Join-Path $Step4 'model-store'
        $PublicSamples = Join-Path $Repo 'samples'
        [void][IO.Directory]::CreateDirectory($ModelStore)
        [void][IO.Directory]::CreateDirectory($PublicSamples)
        [IO.File]::WriteAllText((Join-Path $PublicSamples 'long-public-zh.wav'), 'fixture')
        function Add-Type { }
        $Runs = 5
        $DataRoot = Join-Path $Step4 'warm-meeting'
        $null = Invoke-ReleaseComparison
        $meetingOrder = $order.ToArray()
        $order.Clear()
        $IdleUnloadRounds = 0
        $Runs = 1
        $DataRoot = Join-Path $Step4 'skip-unload'
        $null = Invoke-ReleaseComparison
        $skipOrder = $order.ToArray()
        $order.Clear()
        $Scenario = 'Startup'
        $ColdVariant = 'Rust'
        $DataRoot = Join-Path $Step4 'cold'
        $coldPath = Invoke-ReleaseComparison
        $DataRoot = Join-Path $Step4 'cold-repeated'
        $repeated = Invoke-ReleaseComparison
        $DataRoot = Join-Path $Step4 'invalid-merge'
        $InputReport = @($coldPath, $repeated)
        $rejected = $false
        try { $null = Invoke-ReleaseComparison } catch { $rejected = $_.Exception.Message -match 'one measured launch' }
        $DataRoot = Join-Path $Step4 'merge'
        $InputReport = @($warmPath, $coldPath)
        $merged = Get-Content -LiteralPath (Invoke-ReleaseComparison) -Raw -Encoding UTF8 | ConvertFrom-Json
        @{ rejected = $rejected; order = $startupOrder + $order.ToArray(); groups = $merged.comparison
           meeting = $meetingOrder; skip = $skipOrder } | ConvertTo-Json -Depth 15
        """,
        tmp_path,
    )
    result = json.loads(summary)
    assert result["rejected"]
    assert result["order"] == [
        "Python/warm/True/False",
        "Rust/warm/True/False",
        "Python/warm/False/False",
        "Rust/warm/False/False",
        "Python/warm/False/False",
        "Rust/warm/False/False",
        "Rust/cold/False/False",
        "Rust/cold/False/False",
    ]
    assert result["meeting"] == [
        "Python/warm/True/False",
        "Rust/warm/True/False",
        "Python/warm/False/True",
        "Rust/warm/False/True",
        *(["Python/warm/False/False", "Rust/warm/False/False"] * 4),
    ]
    assert result["skip"] == [
        "Python/warm/True/False",
        "Rust/warm/True/False",
        "Python/warm/False/False",
        "Rust/warm/False/False",
    ]
    assert {(row["variant"], row["temperature"], row["runs"]) for row in result["groups"]} == {
        ("Python", "warm", 2),
        ("Rust", "warm", 2),
        ("Rust", "cold", 1),
    }
