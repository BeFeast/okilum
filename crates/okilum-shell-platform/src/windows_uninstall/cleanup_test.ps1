# Run the generated cleanup with a real Update.exe fixture. Simulate Windows
# hiding its image path and keep every registry operation in memory.
param([string]$Cleanup, [string]$Scratch, [int]$UpdaterPid)
$ErrorActionPreference = 'Stop'
$cleanupBody = [scriptblock]::Create([IO.File]::ReadAllText($Cleanup))
$log = Join-Path $Scratch 'velopack/velopack_BeFeast.Okilum.log'
function Get-Process {
    [CmdletBinding()]
    param([string]$Name, [int]$Id)
    if ($Case -eq 'snapshot failed') {
        Write-Error 'Process enumeration denied'
        return
    }
    $process = Microsoft.PowerShell.Management\Get-Process -Id $UpdaterPid -ErrorAction SilentlyContinue
    if ($process -and !($Case -eq 'unknown without matching snapshot')) {
        [pscustomobject]@{ Id = $process.Id; ProcessName = ($process.ProcessName -replace '\.exe$'); Path = $null }
    }
}
function Start-Sleep([int]$Seconds) {
    if ($Case -eq 'wait for exit' -and $Seconds -eq 1) {
        if (!(Test-Path -LiteralPath $log)) { throw 'Cleanup ran before Update.exe exited' }
        $process = Microsoft.PowerShell.Management\Get-Process -Id $UpdaterPid
        New-Item -Path (Join-Path $Scratch 'updater-release') -ItemType File | Out-Null
        if (!$process.WaitForExit(5000)) { throw 'Update.exe fixture did not exit' }
    }
}
function Get-ChildItem {
    [CmdletBinding()]
    param([string]$LiteralPath, [string]$Filter, [switch]$File, [switch]$Force)
    if ($LiteralPath -eq (Split-Path -Parent $log)) {
        Microsoft.PowerShell.Management\Get-ChildItem -LiteralPath $LiteralPath -Force:$Force
    }
}
function Get-Item {
    [CmdletBinding()]
    param([string]$LiteralPath)
    if ($LiteralPath -like '*Compatibility Assistant*') {
        $item = [pscustomobject]@{}
        Add-Member -InputObject $item -MemberType ScriptMethod -Name GetValueNames -Value {
            @('D:\Moved Okilum\current\okilum.exe', 'D:\Moved Okilum backup\okilum.exe', 'C:\Other\BeFeast.Okilum\okilum.exe')
        }
        $item
    }
}
function Remove-ItemProperty {
    [CmdletBinding()]
    param([string]$LiteralPath, [string]$Name, [switch]$Force)
    $removedRecords.Add($Name)
}
function Remove-Item {
    [CmdletBinding()]
    param([string]$LiteralPath, [switch]$Force, [switch]$Recurse)
    if ($LiteralPath -eq $log) {
        if (Microsoft.PowerShell.Management\Get-Process -Id $UpdaterPid -ErrorAction SilentlyContinue) {
            $violations.Add("${Case}: removed log while Update.exe was alive")
        }
        Microsoft.PowerShell.Management\Remove-Item -LiteralPath $log
    }
}
$violations = [Collections.Generic.List[string]]::new()
$removedRecords = [Collections.Generic.List[string]]::new()
foreach ($Case in @('unknown and running', 'unknown without matching snapshot', 'snapshot failed', 'timeout', 'wait for exit')) {
    Microsoft.PowerShell.Management\Get-ChildItem -LiteralPath $Scratch -Filter 'Okilum-uninstall-cleanup-*.log' |
        Microsoft.PowerShell.Management\Remove-Item
    New-Item -Path $log -ItemType File -Force | Out-Null
    $removedRecords.Clear()
    $body = $cleanupBody
    if ($Case -like 'unknown*') {
        # Use the generated header for a failed Rust parent lookup.
        $body = [scriptblock]::Create([IO.File]::ReadAllText("$Cleanup.unknown"))
    }
    try {
        $output = & $body 3>&1 | Out-String
        if ($Case -eq 'wait for exit') {
            if (Test-Path -LiteralPath $log) { $violations.Add("${Case}: log survived confirmed exit") }
            if (($removedRecords -join '|') -ne 'D:\Moved Okilum\current\okilum.exe') {
                $violations.Add("${Case}: wrong registry records removed ($removedRecords)")
            }
        } else {
            $diagnostics = @(Microsoft.PowerShell.Management\Get-ChildItem -LiteralPath $Scratch -Filter 'Okilum-uninstall-cleanup-*.log')
            $reason = switch ($Case) {
                'snapshot failed' { 'could not establish updater state' }
                'timeout' { 'timed out waiting for Update.exe' }
                default { 'could not identify the uninstall hook parent' }
            }
            $diagnostic = $diagnostics | Where-Object { (Get-Content -LiteralPath $_.FullName -Raw).Contains($reason) }
            if (!$diagnostic) { $violations.Add("${Case}: no diagnostic for $reason") }
            if (!(Test-Path -LiteralPath $log) -or $removedRecords.Count -ne 0) {
                $violations.Add("${Case}: cleanup was not deferred")
            }
            if ($output -notmatch 'cleanup deferred') { $violations.Add("${Case}: no deferral warning") }
        }
    } catch {
        $violations.Add("${Case}: $_")
    }
}
if ($violations.Count) { throw ($violations -join [Environment]::NewLine) }
Write-Output 'PASS: confirmed exit, unknown parent, failed snapshot, timeout, moved install root'
