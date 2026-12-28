#Requires -Version 5.1
<#
.SYNOPSIS
Collect static maintenance metrics from repository source files as JSON on stdout.
.DESCRIPTION
Includes Rust inline tests in test-function counts and source LOC; separate
integration-test files contribute test LOC. SLOC is a lexical approximation
(nonblank lines excluding comment-only lines), not a language parser.
#>
[CmdletBinding()]
param(
    [string]$Repository = (Join-Path $PSScriptRoot '../../..')
)

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath $Repository).Path
$excluded = @('.venv', 'archive', 'target', '__pycache__', 'work')

function Get-SourceFiles([string]$RelativePath, [string]$Extension) {
    $path = Join-Path $root $RelativePath
    if (-not (Test-Path -LiteralPath $path -PathType Container)) { return }
    foreach ($entry in Get-ChildItem -LiteralPath $path) {
        if ($entry.PSIsContainer) {
            if ($entry.Name -notin $excluded -and
                -not ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                $childPath = Join-Path $RelativePath $entry.Name
                Get-SourceFiles $childPath $Extension
            }
        } elseif ($entry.Extension -eq $Extension) {
            $entry
        }
    }
}

function Measure-Source($Files, [string]$Language) {
    $lines = 0
    $sloc = 0
    $tests = 0
    foreach ($file in $Files) {
        $content = [IO.File]::ReadAllLines($file.FullName)
        $lines += $content.Length
        foreach ($line in $content) {
            if ($Language -eq 'rust') {
                if ($line -match '^\s*#\[\s*(?:\w+::)*test(?:\s*\([^\]]*\))?\s*\]') {
                    $tests++
                }
                if ($line -match '^\s*(?://|/\*|\*|$)') { continue }
            } elseif ($Language -eq 'python') {
                if ($line -match '^\s*(?:async\s+)?def\s+test_\w*\s*\(') { $tests++ }
                if ($line -match '^\s*(?:#|$)') { continue }
            }
            $sloc++
        }
    }
    [ordered]@{ files = @($Files).Count; lines = $lines; sloc = $sloc; test_functions = $tests }
}

function Measure-Unit([string]$Name, [string]$Source, [string]$Tests, [string]$Language) {
    $ext = if ($Language -eq 'rust') { '.rs' } else { '.py' }
    $src = Measure-Source @(Get-SourceFiles $Source $ext) $Language
    $test = Measure-Source @(Get-SourceFiles $Tests $ext) $Language
    [ordered]@{
        name = $Name; source = $src; tests = $test
        test_functions = $src.test_functions + $test.test_functions
    }
}

function Read-Source([string]$Path) {
    [IO.File]::ReadAllText((Join-Path $root $Path))
}

function Find-Names([string]$Content, [string]$Pattern) {
    foreach ($match in [regex]::Matches($Content, $Pattern)) {
        $match.Groups['name'].Value
    }
}

function Name-Set($Names) {
    $unique = @($Names | Sort-Object -Unique)
    [ordered]@{ count = $unique.Count; names = $unique }
}

$rust = @(foreach ($crate in Get-ChildItem -LiteralPath (Join-Path $root 'rust/crates') -Directory | Sort-Object Name) {
    if (Test-Path -LiteralPath (Join-Path $crate.FullName 'Cargo.toml')) {
        $base = "rust/crates/$($crate.Name)"
        Measure-Unit $crate.Name "$base/src" "$base/tests" 'rust'
    }
})
$python = @(Measure-Unit 'src/livecaptions_asr' 'src/livecaptions_asr' 'tests/core' 'python'
    foreach ($unit in @('packages/audio-capture', 'packages/meetings', 'packages/translation',
            'packages/desktop-service', 'apps/desktop-backend', 'apps/asr-test')) {
        Measure-Unit $unit "$unit/src" "$unit/tests" 'python'
    }
    Measure-Unit 'scripts + tests/release (shared tooling)' 'scripts' 'tests/release' 'python'
)

# Rust comparison/orchestration tools are Python support code, outside crate LOC.
$rustTools = @(foreach ($directory in Get-ChildItem -LiteralPath (Join-Path $root 'rust/tools') -Directory | Sort-Object Name) {
    if ($directory.Name -in $excluded) { continue }
    $files = @(Get-SourceFiles "rust/tools/$($directory.Name)" '.py')
    $src = Measure-Source @($files | Where-Object { $_.Name -notlike 'test_*.py' }) 'python'
    $test = Measure-Source @($files | Where-Object { $_.Name -like 'test_*.py' }) 'python'
    [ordered]@{
        name = "rust/tools/$($directory.Name)"; source = $src; tests = $test
        test_functions = $src.test_functions + $test.test_functions
    }
})

$doc = Read-Source 'docs/desktop-api.md'
$pyRouter = Read-Source 'apps/desktop-backend/src/livecaptions_backend/protocol.py'
$pyService = Read-Source 'packages/desktop-service/src/livecaptions_service/service.py'
$rsRouter = Read-Source 'rust/crates/lc-backend/src/router.rs'
$rsSettings = Read-Source 'rust/crates/lc-service/src/settings.rs'
$rsNotes = ($rsSettings -split 'match action \{', 2)[1] -split '_ =>', 2
$pyNotes = ($pyService -split 'def note_call\(', 2)[1] -split 'if action not in methods', 2
$docMethods = @(foreach ($row in [regex]::Matches($doc, '(?m)^\|\s*(?<methods>[^|\r\n]+)\|')) {
    Find-Names $row.Groups['methods'].Value '`(?<name>[a-zA-Z0-9_.]+)`'
})
$docMethods += @(Find-Names $doc '(?m)^`(?<name>models\.[a-z]+)`')
$docMethods += @(Find-Names $doc '`(?<name>models\.cancel)`')
$pyMethods = @(Find-Names $pyRouter 'method\s*==\s*"(?<name>[a-zA-Z0-9_.]+)"')
$pyMethods += @(Find-Names $pyNotes[0] '(?m)^\s*"(?<name>[a-z0-9_.]+)": self\.notes\.' | ForEach-Object { "notes.$_" })
# Include every string in a grouped method pattern, even across lines.
$rsDispatch = ($rsRouter -split 'match method \{', 2)[1] -split '(?m)^fn success', 2
$rsMethods = @(Find-Names $rsDispatch[0] '(?m)(?:^\s*|\|\s*)"(?<name>[a-zA-Z0-9_.]+)"\s*(?=\||=>)')
$rsMethods += @(Find-Names $rsNotes[0] '(?m)^\s*"(?<name>[a-z0-9_.]+)"\s*=>' | ForEach-Object { "notes.$_" })

$pyEvents = @(foreach ($file in Get-SourceFiles 'packages/desktop-service/src' '.py') {
    Find-Names ([IO.File]::ReadAllText($file.FullName)) '\b_emit\(\s*"(?<name>[a-z0-9_.]+)"\s*,'
})
# Python summary callback constructs these names from the worker kind.
$summary = Read-Source 'packages/desktop-service/src/livecaptions_service/_summaries.py'
if ($summary -match '_emit\("summary\."\s*\+\s*kind') {
    $worker = Read-Source 'packages/meetings/src/livecaptions_meetings/worker.py'
    $pyEvents += @(Find-Names $worker '(?:_emit|_notify|_publish|on_update)\(\s*"(?<name>summary|busy|error|export)"' |
        ForEach-Object { "summary.$_" })
}
$rsService = Read-Source 'rust/crates/lc-service/src/service.rs'
$rsEvents = @(Find-Names $rsService '\bemit\(\s*"(?<name>[a-z0-9_.]+)"\s*,')
$rsEvents += @(Find-Names $rsService '\b(?:emit_locked|emit_session|emit)\(\s*[^,\r\n]+,\s*"(?<name>[a-z0-9_.]+)"\s*,')
$rsEvents += @(Find-Names $rsService '\(\s*"(?<name>chat\.(?:updated|preview|activity)|summary\.(?:summary|busy|error|export))"\s*,')
$eventSection = ($doc -split '## 事件与生命周期', 2)[1] -split '(?m)^## ', 2
$docEvents = @(foreach ($line in ($eventSection[0] -split '\r?\n')) {
    if ($line -match '^- `') {
        $heading = ($line -split '：| 提供', 2)[0]
        Find-Names $heading '`(?<name>[a-z0-9_.]+)`'
        Find-Names $line '；`(?<name>[a-z0-9_.]+)`(?=：| 提供)'
    }
})
$docEvents += @(Find-Names $doc '`(?<name>chat\.activity|notes\.changed)`')
$docEvents += @(Find-Names $doc '推送 `(?<name>models\.configured)`')
# models.download appears as both a method and an event in the implementations.

$dtoPaths = @('rust/crates/lc-service/src/dto.rs', 'rust/crates/lc-service/src/config.rs',
    'rust/crates/lc-service/src/models.rs', 'rust/crates/lc-service/src/caption_settings.rs',
    'rust/crates/lc-service/src/appearance.rs', 'rust/crates/lc-meetings/src/store.rs')
$dtoFields = @(foreach ($path in $dtoPaths) {
    $source = Read-Source $path
    $count = 0
    foreach ($structure in [regex]::Matches($source, '(?ms)#\[derive\([^\]]*\bSerialize\b[^\]]*\)\][^{}]*?\bstruct\s+\w+[^{}]*\{(?<body>.*?)^\}')) {
        $count += [regex]::Matches($structure.Groups['body'].Value, '(?m)^\s*pub\s+\w+\s*:').Count
    }
    [ordered]@{ path = $path; public_serializable_fields = $count }
})
$csJsonFields = 0
$csProperties = 0
foreach ($file in Get-SourceFiles 'apps/desktop-winui/Models' '.cs') {
    $source = [IO.File]::ReadAllText($file.FullName)
    $csJsonFields += [regex]::Matches($source, '\bJsonPropertyName\s*\(\s*"[^"]+"\s*\)').Count
    $csProperties += [regex]::Matches($source, '(?m)^\s*public\s+[\w<>?,\s]+\s+\w+\s*\{\s*get;\s*(?:set|init);').Count
    foreach ($record in [regex]::Matches($source, '\bpublic\s+(?:sealed\s+)?record\s+\w+\s*\((?<parameters>[^)]+)\)')) {
        $csProperties += [regex]::Matches($record.Groups['parameters'].Value, '(?:^|,)\s*[\w<>?]+\s+\w+\s*(?=,|=|$)').Count
    }
}
function Measure-Release($Paths) {
    $files = @(foreach ($path in $Paths) {
        $lines = [IO.File]::ReadAllLines((Join-Path $root $path)).Length
        [ordered]@{ path = $path; lines = $lines }
    })
    [ordered]@{ file_count = $files.Count; lines = ($files | ForEach-Object { $_.lines } | Measure-Object -Sum).Sum; files = $files }
}

[ordered]@{
    schema_version = 1
    scope = 'Physical LOC; SLOC excludes blank and comment-only lines approximately. Inline Rust tests remain in src LOC; counts include them. Test functions are static declarations, not collected parametrized cases. Rust support Python tools classify test_*.py as tests; they are separate from crate LOC.'
    rust = $rust
    python = $python
    rust_support_python = $rustTools
    protocol = [ordered]@{
        methods = [ordered]@{ documented = Name-Set $docMethods; python = Name-Set $pyMethods; rust = Name-Set $rsMethods }
        events = [ordered]@{ documented = Name-Set $docEvents; python = Name-Set $pyEvents; rust = Name-Set $rsEvents }
        dto = [ordered]@{
            rust_public_serializable_fields = ($dtoFields | ForEach-Object { $_.public_serializable_fields } | Measure-Object -Sum).Sum
            rust_files = $dtoFields
            winui_json_property_attributes = $csJsonFields
            winui_record_and_writable_properties = $csProperties
        }
    }
    release = [ordered]@{
        python = Measure-Release @('scripts/package_desktop.py', 'scripts/package_installer.py', 'installer/YanChuan.nsi', 'scripts/verify_portable_desktop.py')
        rust = Measure-Release @('scripts/rust_release_assets.py', 'scripts/package_desktop_rust.py', 'scripts/package_installer_rust.py', 'installer/YanChuan-rust.nsi', 'scripts/verify_portable_rust.py')
    }
} | ConvertTo-Json -Depth 12

