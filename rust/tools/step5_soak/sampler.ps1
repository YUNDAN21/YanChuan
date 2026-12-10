#requires -Version 5.1
# Persistent sampler: one PID request per line, one JSON response per line.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
while ($null -ne ($line = [Console]::ReadLine())) {
    $targetId = [int]$line
    try {
        $process = Get-Process -Id $targetId
        $privateWorkingSet = $null
        $commit = $process.PrivateMemorySize64
        $privateCounterError = $null
        try {
            $rows = @(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$targetId" -OperationTimeoutSec 3)
            if ($rows.Count -ne 1) { throw 'Missing private process counters' }
            $privateWorkingSet = [long]$rows[0].WorkingSetPrivate
            $commit = [long]$rows[0].PrivateBytes
        } catch {
            $privateCounterError = $_.Exception.Message
        }
        $gpu = @()
        try {
            $gpu = @(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter ("Name LIKE 'pid_{0}_%'" -f $targetId) -OperationTimeoutSec 3)
        } catch { }
        if (-not $gpu.Count) {
            try {
                $gpu = @(Get-Counter '\GPU Process Memory(*)\Dedicated Usage' |
                    ForEach-Object { $_.CounterSamples } |
                    ForEach-Object { @{ Name = $_.InstanceName; DedicatedUsage = $_.CookedValue } })
            } catch { }
        }
        $dedicated = $null
        if ($gpu.Count) {
            foreach ($item in $gpu) {
                if ($item.Name -like ('pid_{0}_*' -f $targetId)) {
                    if ($null -eq $dedicated) { $dedicated = 0.0 }
                    $dedicated += [double]$item.DedicatedUsage
                }
            }
        }
        $result = @{
            pid = $targetId
            private_working_set_bytes = $privateWorkingSet
            commit_bytes = $commit
            working_set_bytes = $process.WorkingSet64
            peak_working_set_bytes = $process.PeakWorkingSet64
            dedicated_gpu_bytes = $dedicated
            private_counter_error = $privateCounterError
            handles = $process.HandleCount
            threads = $process.Threads.Count
        }
    } catch {
        $result = @{ pid = $targetId; error = $_.Exception.Message }
    }
    [Console]::WriteLine((ConvertTo-Json -InputObject $result -Compress))
}
