#requires -Version 5.1
[CmdletBinding()]
param(
    [ValidateRange(1,100)][int]$Runs = 5,
    [ValidateRange(2,100)][int]$PythonRuns = 2,
    [ValidateRange(0.001,10000)][double]$Speed = 12,
    [ValidateRange(1,1000)][int]$Loops = 10,
    [string]$RustBackend,
    [string]$ModelStore = $env:LC_MODELS,
    [string]$NativeLibrary,
    [string]$OrtLibrary = $env:LC_ORT_DLL,
    [string]$Device = 'Vulkan1',
    [string]$Corpus,
    [switch]$DryRun
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$Repo = [IO.Path]::GetFullPath((Join-Path $PSScriptRoot '../../..'))
$Tool = $PSScriptRoot
$Project = Join-Path $Repo 'apps/desktop-backend'
$Soak = Join-Path $Repo 'work/rust/step5/soak'
$Output = Join-Path $Soak ('run-' + [DateTime]::UtcNow.ToString('yyyyMMddTHHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0,8))
if (-not $RustBackend) { $RustBackend = Join-Path $Repo 'work/rust/target/n1a/release/yanchuan-backend.exe' }
if (-not $ModelStore) { $ModelStore = Join-Path (Split-Path $Repo -Parent) 'LiveCaptions/models' }
if (-not $NativeLibrary) { $NativeLibrary = Join-Path $Repo 'runtime/native/win-x64/crispasr.dll' }
if (-not $OrtLibrary) { $OrtLibrary = Join-Path $Project '.venv/Lib/site-packages/onnxruntime/capi/onnxruntime.dll' }
if (-not $Corpus) { $Corpus = Join-Path (Split-Path $Repo -Parent) 'LiveCaptions/work/native-migration/corpus.json' }
$Audio = Join-Path $Output 'master/master.wav'
$Manifest = Join-Path $Output 'master/manifest.json'
$SpeedString = $Speed.ToString([Globalization.CultureInfo]::InvariantCulture)
$env:UV_OFFLINE = '1'
$env:PYTHONUTF8 = '1'
$env:PYTHONDONTWRITEBYTECODE = '1'

function Invoke-Python([string[]]$Arguments) {
    $all = @('run', '--project', $Project, '--no-sync', 'python') + $Arguments
    if ($DryRun) {
        Write-Output ('uv ' + (($all | ForEach-Object { '"' + $_ + '"' }) -join ' '))
    } else {
        & uv @all
        if ($LASTEXITCODE -ne 0) { throw "Tool failed with exit code $LASTEXITCODE" }
    }
}

if (-not $DryRun) {
    foreach ($file in @($RustBackend, $NativeLibrary, $OrtLibrary, $Corpus)) {
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "Missing input: $file" }
    }
    if (-not (Test-Path -LiteralPath $ModelStore -PathType Container)) { throw "Missing model store: $ModelStore" }
}
# Three fresh Rust processes (or fewer if -Runs is reduced); remaining runs use the last one.
$cold = [Math]::Min(3, $Runs)
$groups = @(for ($i = 1; $i -le $cold; $i++) {
    $repeat = if ($i -eq $cold) { $Runs - $cold + 1 } else { 1 }
    @{ name = ('rust-{0:D2}' -f $i); variant = 'rust'; repeat = $repeat }
}) + @(@{ name = 'python-01'; variant = 'python'; repeat = $PythonRuns })
if (-not $DryRun) {
    [void][IO.Directory]::CreateDirectory($Output)
    $plan = @{ groups = $groups; loops = $Loops; speed = $Speed; device = $Device }
    [IO.File]::WriteAllText((Join-Path $Output 'plan.json'), (ConvertTo-Json -InputObject $plan -Depth 5), (New-Object System.Text.UTF8Encoding($false)))
}
$failure = $null
try {
    Invoke-Python @((Join-Path $Tool 'build_soak_audio.py'), '--corpus', $Corpus, '--output', (Join-Path $Output 'master'))
    foreach ($group in $groups) {
        $arguments = @((Join-Path $Tool 'run_group.py'), '--variant', $group.variant,
            '--output', (Join-Path $Output $group.name), '--audio', $Audio, '--model-store', $ModelStore,
            '--native-library', $NativeLibrary, '--ort-library', $OrtLibrary, '--device', $Device,
            '--speed', $SpeedString, '--loops', [string]$Loops, '--repeat', [string]$group.repeat)
        if ($group.variant -eq 'rust') { $arguments += @('--backend', $RustBackend) }
        Invoke-Python $arguments
    }
} catch {
    $failure = $_
} finally {
    Write-Output "Results: $Output"
    if ($DryRun -or (Test-Path -LiteralPath $Manifest -PathType Leaf)) {
        try {
            Invoke-Python @((Join-Path $Tool 'analyze_soak.py'), '--run-dir', $Output, '--manifest', $Manifest)
        } catch {
            if ($null -eq $failure) { $failure = $_ }
        }
    }
}
if ($null -ne $failure) { throw $failure }