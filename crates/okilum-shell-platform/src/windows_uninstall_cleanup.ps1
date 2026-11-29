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
# The running Update.exe is waited on by its id too (#3330): its path cannot be
# read when it runs elevated or as another user (a machine-wide install).
$prefix = $Root.TrimEnd('\') + '\'
for ($i = 0; $i -lt 3600; $i++) {
    $running = ($Updater -and (Get-Process -Id $Updater -EA SilentlyContinue | Where-Object { $_.ProcessName -eq 'Update' })) -or
        (Get-Process Update -EA SilentlyContinue | Where-Object { $_.Path -and $_.Path.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) })
    if (-not $running) { break }
    Start-Sleep 1
}
Start-Sleep 2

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
        # Paths may be spelled with a known-folder GUID instead of %LOCALAPPDATA%.
        $name.StartsWith($prefix, [StringComparison]::OrdinalIgnoreCase) -or $name -like '*\BeFeast.Okilum\*' -or $ids -contains $name -or
            $name -like 'BeFeast.Okilum.*' -or $name -like '*_okilum'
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
