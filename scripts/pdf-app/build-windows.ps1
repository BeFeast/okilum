# Build the standalone app and exercise the unsigned Velopack path.
$ErrorActionPreference = 'Stop'
function Checked([scriptblock] $Command) {
    & $Command
    if ($LASTEXITCODE -ne 0) { throw "Command failed ($LASTEXITCODE): $Command" }
}
$env:OKILUM_RELEASE_VERSION = $env:OKILUM_PDF_VERSION
$payload = 'dist/pdf-windows/payload'
$env:RUSTFLAGS = '-C target-feature=+crt-static'
$wrapper = Join-Path $env:RUNNER_TEMP 'okilum-pdf-rustc-wrapper.exe'
Checked { rustc --edition=2021 scripts/ci/windows-rustc.rs -o $wrapper }
$env:RUSTC_WRAPPER = $wrapper
Checked { bash scripts/vendor-setup.sh }
Checked { bash scripts/vendor-setup.sh --verify }
Checked { cargo build --locked --release --target x86_64-pc-windows-msvc -p okilum-pdf-app --bin okilum-pdf }
Copy-Item target/x86_64-pc-windows-msvc/release/okilum-pdf.exe $payload
Checked { python scripts/third-party-notices.py --stage $payload }
Checked { python scripts/pdfium-setup.py win-x64 $payload "$payload/licenses/PDFium" }
Checked { python -c "import ctypes, pathlib; ctypes.WinDLL(str(pathlib.Path('dist/pdf-windows/payload/pdfium.dll').resolve())).FPDF_InitLibrary" }
Checked { python scripts/ci/stage-windows-shaders.py $payload }

$tools = 'dist/pdf-windows/velopack'
New-Item -ItemType Directory -Force $tools | Out-Null
Checked { python scripts/pinned_download.py --url https://github.com/velopack/velopack/releases/download/1.2.161/vpk.1.2.161.nupkg --fallback https://api.github.com/repos/velopack/velopack/releases/assets/598072248 --sha256 2b56ce117f803fc70c103cb423bd040e395e40370f6ff6e10818e9ff9c26a323 --destination "$tools/vpk.zip" }
Expand-Archive "$tools/vpk.zip" -DestinationPath $tools -Force
Checked { bash scripts/windows/pack.sh $tools $payload dist/pdf-windows/unsigned okilum-pdf }
