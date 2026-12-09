[CmdletBinding()]
param(
    [switch]$SkipClient,
    [string[]]$Only
)

$repoRoot = Split-Path -Parent $PSScriptRoot
$python = @('uv', '--no-cache', 'run')
$service = $python + @('--project', 'packages/desktop-service', '--no-sync')
$backend = $python + @('--project', 'apps/desktop-backend', '--no-sync')
$pytest = @('pytest', '-q', '-p', 'no:cacheprovider')
$pytestModule = @('python', '-m') + $pytest
$lintPaths = @('src', 'tests', 'packages', 'apps', 'scripts')

$suites = @(
    @{ Name = 'root-core'; Kind = 'pytest'; Command = $python + @('--no-sync') + $pytest + 'tests/core' }
    @{ Name = 'meetings'; Kind = 'pytest'; Command = $python + @('--project', 'packages/meetings', '--no-sync') + $pytest + 'packages/meetings/tests' }
    @{ Name = 'desktop-service'; Kind = 'pytest'; Command = $service + $pytest + 'packages/desktop-service/tests' }
    @{ Name = 'translation'; Kind = 'pytest'; Command = $python + @('--project', 'packages/translation', '--no-sync') + $pytest + 'packages/translation/tests' }
    @{ Name = 'audio-capture'; Kind = 'pytest'; Command = $service + $pytestModule + 'packages/audio-capture/tests' }
    @{ Name = 'desktop-backend'; Kind = 'pytest'; Command = $backend + $pytest + 'apps/desktop-backend/tests' }
    @{ Name = 'asr-test'; Kind = 'pytest'; Command = $python + @('--project', 'apps/asr-test', '--no-sync') + $pytest + 'apps/asr-test/tests' }
    @{ Name = 'release'; Kind = 'pytest'; NeedsGit = $true; Command = $backend + $pytestModule + 'tests/release' }
    @{ Name = 'lint-check'; Kind = 'ruff'; Command = $backend + @('ruff', 'check', '--no-cache', '--output-format', 'concise') + $lintPaths }
    @{ Name = 'lint-format'; Kind = 'ruff'; Command = $backend + @('ruff', 'format', '--no-cache', '--check') + $lintPaths }
    @{ Name = 'C#-client'; Kind = 'client'; Command = @('dotnet', 'run', '--project', 'apps/desktop-winui/tests/ClientTests.csproj') }
    @{ Name = 'publication-scan'; Kind = 'publication'; NeedsGit = $true; Command = $backend + @('python', 'scripts/check_publication.py') }
)

# powershell.exe -File accepts one comma-separated argument for a string array.
$requested = @($Only -split ',' | ForEach-Object { $_.Trim() } | Where-Object { $_ })
if ($PSBoundParameters.ContainsKey('Only') -and
    (-not $requested -or @($requested | Where-Object { $_ -notin $suites.Name }).Count)) {
    Write-Host ('-Only accepts these suite names: ' + ($suites.Name -join ', '))
    exit 2
}
$selected = @($suites | Where-Object {
    (-not $requested -or $_.Name -in $requested) -and
    (-not $SkipClient -or $_.Kind -ne 'client')
})

function Find-VisualStudioGit {
    $programFiles = ${env:ProgramFiles(x86)}
    if (-not $programFiles) { return }
    $vswhere = Join-Path $programFiles 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere -PathType Leaf)) { return }

    # Windows PowerShell can wrap native stderr as error records.
    $ErrorActionPreference = 'Continue'
    $installations = @(& $vswhere -all -products '*' -property installationPath 2>$null)
    foreach ($installation in $installations) {
        if (-not $installation) { continue }
        $gitDir = Join-Path $installation 'Common7\IDE\CommonExtensions\Microsoft\TeamFoundation\Team Explorer\Git\cmd'
        if ((Test-Path -LiteralPath $gitDir -PathType Container) -and
            (Test-Path -LiteralPath (Join-Path $gitDir 'git.exe') -PathType Leaf)) {
            return $gitDir
        }
    }
}

function Invoke-SuiteCommand($Command, $GitDirectory) {
    $ErrorActionPreference = 'Continue'
    $PSNativeCommandUseErrorActionPreference = $false
    $application = Get-Command $Command[0] -CommandType Application -ErrorAction SilentlyContinue |
        Select-Object -First 1
    if (-not $application) {
        return @{ ExitCode = 127; Lines = @(); Detail = "$($Command[0]) was not found on PATH." }
    }
    $arguments = $Command[1..($Command.Length - 1)]
    $originalPath = $env:Path
    try {
        if ($GitDirectory) { $env:Path = "$GitDirectory;$originalPath" }
        $output = @(& $application.Source @arguments 2>&1)
        $code = $LASTEXITCODE
    }
    finally {
        if ($GitDirectory) { $env:Path = $originalPath }
    }
    return @{ ExitCode = $code; Lines = @($output | ForEach-Object { ([string]$_).Trim() }) }
}

function Get-SuiteDetail($Kind, $Result) {
    if ($Result.Detail) { return $Result.Detail }
    if ($Kind -eq 'publication') {
        $report = ($Result.Lines -join "`n") | ConvertFrom-Json -ErrorAction SilentlyContinue
        if ($null -ne $report -and $null -ne $report.candidate_files) {
            return ('{0} candidate files scanned, {1} findings' -f $report.candidate_files, @($report.findings).Count)
        }
    }

    # Print only recognizable summaries. Raw errors and test traces can include config values.
    $pattern = switch ($Kind) {
        'pytest' { '^(?:=+\s*)?(?:(?:\d+ (?:passed|failed|skipped|errors?|warnings?|deselected|xfailed|xpassed)(?:, )?)+|no tests ran) in \d+(?:\.\d+)?s(?:\s+\(\d+:\d+:\d+\))?(?:\s*=+)?$' }
        'ruff' { '^(?:All checks passed!|Found \d+ errors?\.|\d+ files? (?:already formatted|would be reformatted)(?:, \d+ files? already formatted)?)$' }
        'client' { '^PASS: real C# / Python process, correlation, UTF8, draft isolation, events, semantic layout, restart and reconnect$|^The build failed\. Fix the build errors and run again\.$' }
    }
    if ($pattern) {
        $line = $Result.Lines | Where-Object { $_ -match $pattern } | Select-Object -Last 1
        if ($line) { return $line }
    }
    if ($Kind -eq 'client') {
        $diagnostics = [regex]::Matches(($Result.Lines -join "`n"), '\berror ((?:NU|MSB|CS)\d{4})\b')
        if ($diagnostics.Count) {
            return ('dotnet reported ' + $diagnostics[$diagnostics.Count - 1].Groups[1].Value + '.')
        }
    }
    if ($Result.Lines -match '^error: Failed to initialize cache') { return 'uv could not initialize its cache.' }
    if ($Result.Lines -match '^error: Failed to spawn:') { return 'uv could not start the suite command.' }
    return "Exit code $($Result.ExitCode)."
}

$results = @()
$originalBytecode = $env:PYTHONDONTWRITEBYTECODE
$scratch = $null
Push-Location -LiteralPath $repoRoot
try {
    $env:PYTHONDONTWRITEBYTECODE = '1'
    $scratch = [IO.Directory]::CreateDirectory(
        (Join-Path ([IO.Path]::GetTempPath()) ('livecaptions-tests-' + [Guid]::NewGuid().ToString('N')))
    )
    $gitDirectory = $null
    if (@($selected | Where-Object { $_.NeedsGit }).Count -and
        -not (Get-Command git -CommandType Application -ErrorAction SilentlyContinue)) {
        $gitDirectory = Find-VisualStudioGit
    }

    foreach ($suite in $selected) {
        Write-Host "Running $($suite.Name)..."
        $timer = [Diagnostics.Stopwatch]::StartNew()
        try {
            $command = $suite.Command
            if ($suite.Kind -eq 'pytest') {
                $command += @('--basetemp', (Join-Path $scratch.FullName $suite.Name))
            }
            if ($suite.Kind -eq 'client') {
                # An existing in-tree obj folder can otherwise be picked up as source
                # when MSBuild's current intermediate output is outside the repo.
                $command += @(
                    '--artifacts-path', (Join-Path $scratch.FullName 'client-build'),
                    '--property:DefaultItemExcludesInProjectFolder=obj/**%3Bbin/**',
                    '--', $repoRoot
                )
            }
            $suiteGit = $null
            if ($suite.NeedsGit) { $suiteGit = $gitDirectory }
            $result = Invoke-SuiteCommand $command $suiteGit
            $detail = Get-SuiteDetail $suite.Kind $result
            $status = 'PASS'
            if ($result.ExitCode -ne 0) { $status = 'FAIL' }
        }
        catch {
            $status = 'FAIL'
            $detail = 'Suite could not run or report its result.'
        }
        $timer.Stop()
        $duration = $timer.Elapsed.TotalSeconds.ToString('0.00', [Globalization.CultureInfo]::InvariantCulture)
        $results += [pscustomobject]@{ Name = $suite.Name; Status = $status; Detail = $detail; Duration = $duration }
    }
}
finally {
    $env:PYTHONDONTWRITEBYTECODE = $originalBytecode
    Pop-Location
    if ($scratch -and $scratch.Exists) {
        try { Remove-Item -LiteralPath $scratch.FullName -Recurse -Force -ErrorAction Stop }
        catch { Write-Warning 'Could not remove the temporary test directory.' }
    }
}

Write-Host 'Test summary'
foreach ($result in $results) {
    Write-Host ('{0} | {1} | {2} | {3}s' -f $result.Name, $result.Status, $result.Detail, $result.Duration)
}
if ($results.Status -contains 'FAIL') { exit 1 }
exit 0
