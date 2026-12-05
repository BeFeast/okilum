# Unsigned PR packaging only. Publication and signing remain on local runners.
$ErrorActionPreference = 'Stop'
function Checked([scriptblock] $Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "Command failed ($LASTEXITCODE): $Command" }
}
$env:OKILUM_SOURCE_COMMIT = (git rev-parse HEAD).Trim()
$env:OKILUM_BUILD_VERSION = [string](5000 + [int]$env:GITHUB_RUN_NUMBER)
$env:OKILUM_RELEASE_VERSION = "0.1.$env:OKILUM_BUILD_VERSION"
$payload = Join-Path $env:GITHUB_WORKSPACE 'target/windows-dist'
$env:OKILUM_WINDOWS_ICON = Join-Path $payload 'okilum.ico'
if (!(Test-Path $env:OKILUM_WINDOWS_ICON)) { throw 'Approved icon artifact is missing' }
$env:RUSTFLAGS = '-C target-feature=+crt-static'
# GPUI runtime shaders must resolve inside the installed payload.
$wrapper = Join-Path $env:RUNNER_TEMP 'okilum-rustc-wrapper.exe'
Checked { rustc --edition=2021 scripts/ci/windows-rustc.rs -o $wrapper }
# Regression control: cmd.exe used to split quoted --check-cfg values.
$probe = Join-Path $env:RUNNER_TEMP 'okilum-wrapper-probe.rs'
'fn main() {}' | Set-Content $probe
$probeExe = Join-Path $env:RUNNER_TEMP 'okilum-wrapper-probe.exe'
Checked { & $wrapper (Get-Command rustc).Source $probe --crate-name wrapper_probe --check-cfg 'cfg(feature, values("a b", "c"))' -o $probeExe }
if (!(Test-Path $probeExe)) { throw 'Wrapper argument-preservation positive control failed' }
$cliTests = Join-Path $env:RUNNER_TEMP 'okilum-cli-tests.exe'
Checked { rustc --edition=2021 --test crates/okilum-shell/src/windows_cli.rs -o $cliTests }
Checked { & $cliTests }
$env:RUSTC_WRAPPER = $wrapper
Checked { rustc -Vv }
Checked { bash scripts/vendor-setup.sh }
Checked { bash scripts/vendor-setup.sh --verify }
Checked { cargo build --locked --target x86_64-pc-windows-msvc --profile windows-diagnostic -p okilum-shell --bin okilum --bin okilum-cli --no-default-features }
Copy-Item target/x86_64-pc-windows-msvc/windows-diagnostic/okilum.exe $payload
Checked { python scripts/ci/check-windows-shader-path.py (Join-Path $payload 'okilum.exe') }
$cliDir = Join-Path $payload 'cli'
New-Item -ItemType Directory -Force $cliDir | Out-Null
$cli = Join-Path $cliDir 'okilum.exe'
Copy-Item target/x86_64-pc-windows-msvc/windows-diagnostic/okilum-cli.exe $cli
Checked { python scripts/windows/pe.py console $cli }
$help = & $cli --help | Out-String
if ($LASTEXITCODE -ne 0 -or $help -notmatch 'USAGE:' -or $help -notmatch '--build-info') {
    throw "Okilum console launcher lost --help output: $help"
}
$info = & $cli --build-info | Out-String
if ($LASTEXITCODE -ne 0 -or $info -notmatch "(?m)^source: $env:OKILUM_SOURCE_COMMIT\s*$") {
    throw "Okilum console launcher lost --build-info output: $info"
}
$signIn = & $cli t3-sign-in --help | Out-String
if ($LASTEXITCODE -ne 0 -or $signIn -notmatch 'Usage: okilum t3-sign-in') {
    throw "Okilum console launcher lost t3-sign-in help: $signIn"
}
$servicePath = & $cli service-path 2>&1 | Out-String
if ($LASTEXITCODE -ne 64 -or $servicePath -notmatch 'Usage: okilum service-path') {
    throw "Okilum console launcher lost service-path stderr or exit status: $servicePath"
}
# The sync supervisor (#1013) ships in the package, exactly as the cross-build packs it;
# without this the PR lane would pass while never building it. Same profile and flags.
Checked { cargo build --locked --target x86_64-pc-windows-msvc --profile windows-diagnostic -p okilum-sync-supervisor }
Copy-Item target/x86_64-pc-windows-msvc/windows-diagnostic/okilum-sync-supervisor.exe $payload
# GUI subsystem, or a login task would flash a console window.
Checked { python scripts/windows/pe.py gui (Join-Path $payload 'okilum-sync-supervisor.exe') }
Checked { python scripts/third-party-notices.py --stage $payload }
Checked { python scripts/pdfium-setup.py win-x64 $payload (Join-Path $payload "licenses/PDFium") }
Copy-Item docs/windows-delivery.md "$payload/README.md"
Checked { python scripts/ci/stage-windows-shaders.py $payload }
$tools = Join-Path $env:RUNNER_TEMP 'okilum-vpk'
New-Item -ItemType Directory -Force $tools | Out-Null
$archive = Join-Path $tools 'vpk.zip'
Invoke-WebRequest 'https://github.com/velopack/velopack/releases/download/1.2.161/vpk.1.2.161.nupkg' -OutFile $archive
if ((Get-FileHash $archive -Algorithm SHA256).Hash.ToLower() -ne '2b56ce117f803fc70c103cb423bd040e395e40370f6ff6e10818e9ff9c26a323') {
    throw 'Pinned Velopack archive checksum mismatch'
}
Expand-Archive $archive -DestinationPath $tools -Force
$channel = (Get-Content scripts/windows/channel.json | ConvertFrom-Json).default_channel
Checked { dotnet "$tools/tools/net8.0/any/vpk.dll" pack --packId BeFeast.Okilum --packTitle Okilum --packAuthors BeFeast --packVersion $env:OKILUM_RELEASE_VERSION --packDir $payload --mainExe okilum.exe --runtime win-x64 --channel $channel --icon $env:OKILUM_WINDOWS_ICON --exclude '.*\.(pdb|zip|sha256)$|metadata\.json' --outputDir target/windows-release --skip-updates --yes }
if (!(Get-ChildItem target/windows-release -Filter '*.nupkg')) { throw 'Packager produced no package' }
# What Velopack actually packed, not what was meant to go in.
Add-Type -AssemblyName System.IO.Compression.FileSystem
# Exactly this build's package: a stale one from an earlier run in the same workspace
# must not stand in for it.
$full = @(Get-ChildItem target/windows-release -Filter "BeFeast.Okilum-$($env:OKILUM_RELEASE_VERSION)-$channel-full.nupkg")
if ($full.Count -ne 1) { throw "Expected one full package for $($env:OKILUM_RELEASE_VERSION), found $($full.Count)" }
$full = $full[0]
$zip = [System.IO.Compression.ZipFile]::OpenRead($full.FullName)
try {
    if (!($zip.Entries | Where-Object { $_.FullName -eq 'lib/app/okilum-sync-supervisor.exe' })) {
        throw 'okilum-sync-supervisor.exe is not in the package'
    }
    if (!($zip.Entries | Where-Object { $_.FullName -eq 'lib/app/pdfium.dll' })) {
        throw 'pdfium.dll is not in the package'
    }
    if (!($zip.Entries | Where-Object { $_.FullName -eq 'lib/app/cli/okilum.exe' })) {
        throw 'The console launcher is not in the package'
    }
} finally { $zip.Dispose() }
