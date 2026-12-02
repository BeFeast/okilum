# Okilum uninstall, the part that must wait for Velopack's Update.exe to exit (#974).
# app_footprint::uninstall prepends $Root (the install root), $Updater (the process id
# of the Update.exe running this uninstall, 0 when unknown), $Local (%LOCALAPPDATA%)
# $Drafts (Okilum's editor drafts folder, one spelling per line, #3307; empty: none),
# $Remove (remove Okilum's records), $Notify (list the drafts that stay),
# and $SyncWarning (empty when no Sync warning is needed).
#
# Velopack appends to its per-app log after the hook, and Explorer records the
# shortcuts and executables while they are removed, so this runs once Update.exe
# is gone. An interactive uninstall waits on its "complete" dialog; give it an hour.
# A successful snapshot is required to tell "updater exited" apart from
# "query failed". The verified parent PID does not require image-path access.
$prefix = $Root.TrimEnd('\') + '\'
function Test-UpdaterRunning {
    foreach ($process in Get-Process -ErrorAction Stop) {
        if ($Updater -and $process.Id -eq $Updater) { return $true }
        if ($process.ProcessName -eq 'Update') {
            $path = $process.Path
            if (!$path -or $path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)) {
                return $true
            }
        }
    }
    return $false
}

$completed = $false
$waitFailure = 'timed out waiting for Update.exe'
try {
    for ($i = 0; $i -lt 3600; $i++) {
        if (!(Test-UpdaterRunning)) {
            # Let the shell finish recording paths, then verify the quiet period.
            Start-Sleep 2
            if (!(Test-UpdaterRunning)) {
                $completed = $true
                break
            }
        }
        Start-Sleep 1
    }
} catch {
    $waitFailure = "could not establish updater state: $($_.Exception.Message)"
}

if ($Remove -and (!$Updater -or !$completed)) {
    $reason = if (!$Updater) { 'could not identify the uninstall hook parent' } else { $waitFailure }
    $message = "Okilum uninstall cleanup deferred for '$Root': $reason."
    Write-Warning $message
    # The helper has no console. Leave diagnostics away from files owned by
    # Velopack and the installation it is removing.
    try {
        $file = Join-Path ([IO.Path]::GetTempPath()) ("Okilum-uninstall-cleanup-{0}.log" -f [guid]::NewGuid())
        New-Item -Path $file -ItemType File -Value ($message + [Environment]::NewLine) -ErrorAction Stop | Out-Null
    } catch {
        Write-Warning "Could not write uninstall cleanup diagnostic: $($_.Exception.Message)"
    }
    $Remove = $false
}

if ($SyncWarning) {
    Add-Type -AssemblyName System.Windows.Forms
    [void][System.Windows.Forms.MessageBox]::Show($SyncWarning, 'Okilum: Sync status unverified', 'OK', 'Warning')
}

if ($Remove) {
    $dumps = Join-Path $Local 'CrashDumps'
    Get-ChildItem -LiteralPath $dumps -Filter 'okilum.exe.*' -File -Force -EA SilentlyContinue |
        Remove-Item -Force -EA SilentlyContinue

    $folder = Join-Path $Local 'velopack'
    Remove-Item -LiteralPath (Join-Path $folder 'velopack_BeFeast.Okilum.log') -Force -EA SilentlyContinue
    if (-not (Get-ChildItem -LiteralPath $folder -Force -EA SilentlyContinue)) {
        Remove-Item -LiteralPath $folder -Force -EA SilentlyContinue
    }

    # What Windows keeps about Okilum's executables, shortcuts and links. Each value
    # is matched by our install root, our app ids or our link and Markdown names, so
    # nothing that belongs to another program is touched.
    $ids = @('velopack.BeFeast.Okilum', 'com.befeast.okilum')
    function Test-Ours([string]$name) {
        # UserAssist can spell LocalAppData with its known-folder GUID.
        $localAppData = '{F1B32785-6FBA-4FCF-9D55-7B8E7F157091}'
        if ($name.StartsWith($localAppData + '\', [StringComparison]::OrdinalIgnoreCase)) {
            $name = $Local.TrimEnd('\') + $name.Substring($localAppData.Length)
        }
        if ($name -match '[\\/]') {
            return $name.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase)
        }
        $ids -contains $name -or $name -like 'BeFeast.Okilum.*' -or $name -like '*_okilum'
    }
    function Remove-Values([string]$key, [scriptblock]$decode = { param($n) $n }) {
        $item = Get-Item -LiteralPath $key -EA SilentlyContinue
        if (-not $item) { return }
        foreach ($name in $item.GetValueNames()) {
            if (Test-Ours (& $decode $name)) { Remove-ItemProperty -LiteralPath $key -Name $name -Force -EA SilentlyContinue }
        }
    }
    Remove-Values 'HKCU:\Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache' {
        param($n) $n -replace '\.(FriendlyAppName|ApplicationCompany)$', ''
    }
    Remove-Values 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Compatibility Assistant\Store'
    Remove-Values 'HKCU:\Software\Microsoft\Windows\CurrentVersion\ApplicationAssociationToasts'
    Remove-Values 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Search\JumplistData'
    foreach ($id in $ids) {
        Remove-Item -LiteralPath "HKCU:\Software\Microsoft\Windows\CurrentVersion\Start\TileProperties\W~$id" -Recurse -Force -EA SilentlyContinue
    }
    # UserAssist value names are ROT13 of the executable path or app id.
    function ConvertFrom-Rot13([string]$text) {
        -join ($text.ToCharArray() | ForEach-Object {
            $c = [int]$_
            if ($c -ge 65 -and $c -le 90) { [char](65 + ($c - 65 + 13) % 26) }
            elseif ($c -ge 97 -and $c -le 122) { [char](97 + ($c - 97 + 13) % 26) }
            else { $_ }
        })
    }
    foreach ($count in Get-ChildItem 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Explorer\UserAssist' -EA SilentlyContinue) {
        Remove-Values (Join-Path $count.PSPath 'Count') { param($n) ConvertFrom-Rot13 $n }
    }
}

# Unsaved drafts that could not be exported stay in Okilum's drafts folder
# (#3307). They are listed from disk, so the list is right even when Velopack
# ended the hook before the purge finished. $Drafts holds every spelling of
# the folder (as named, resolved); the first one that still exists is read.
$folder = $Drafts -split "`n" | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
if ($Notify -and $folder) {
    $text = $null
    try {
        $kept = @(Get-ChildItem -LiteralPath $folder -File -Force -ErrorAction Stop | Where-Object {
            $_.Extension -eq '.json' -or ($_.Name -like '.okilum-save-*' -and $_.Extension -in '.prepared', '.previous', '.raced')
        })
    } catch {
        $kept = @()
        $text = "Okilum could not check its unsaved drafts folder $($folder): $($_.Exception.Message)`n`nIt may still hold unsaved drafts that could not be saved to Documents\Okilum unsaved drafts."
    }
    if ($kept.Count -gt 0) {
        $shown = foreach ($file in ($kept | Select-Object -First 10)) {
            $note = 'unknown note'
            try {
                $parsed = Get-Content -LiteralPath $file.FullName -Raw -Encoding UTF8 -ErrorAction Stop | ConvertFrom-Json
                if ($parsed.path) { $note = $parsed.path }
            } catch { }
            "* $note`n  $($file.FullName)"
        }
        $text = "$($kept.Count) unsaved draft(s) were kept in $($folder): Okilum could not save them to Documents\Okilum unsaved drafts, or could not finish removing its data.`n`n" + ($shown -join "`n`n")
        if ($kept.Count -gt 10) { $text += "`n`n...and $($kept.Count - 10) more in the same folder." }
        $text += "`n`nThe draft text is the `"text`" field of each file. Installing Okilum again and opening the note also offers to recover it."
    }
    if ($text) {
        Add-Type -AssemblyName System.Windows.Forms
        [void][System.Windows.Forms.MessageBox]::Show($text, 'Okilum: unsaved drafts were kept', 'OK', 'Warning')
    }
}
