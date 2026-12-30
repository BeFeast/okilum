# Windows installation and updates

Windows Reader uses Velopack 1.2.161. A Linux CI runner cross-compiles with
cargo-xwin and packages unsigned Beta Setup.exe/full/delta/feed artifacts with
`vpk [win] pack`. No Windows runner, Wine or user-installed .NET is required.
Since #2927 (Okilum left baldr, Oleg 14.11) the beta build and `vpk pack` run on
a GitHub-hosted runner (`windows-beta` in `.github/workflows/forgejo-windows-release.yml`).
The Forgejo `windows-release` `release` job is a `bridge` waiter
(`scripts/releases/windows_handoff.py`). As for the Arch beta, orchestration always
comes from the current workflow commit and only the product source is pinned, so an
older commit (#1040) that predates the handoff still builds. The waiter pushes the
workflow commit to a write-once GitHub ref and dispatches the hosted job on it with
the product source, the Forgejo build number (`5000 +` run number) and the embedded
Authenticode policy variables. It accepts exactly one run of that ref, proven by that
attempt's jobs, and only an artifact uploaded by that attempt with a matching sha256
digest. For a main beta it then hands release-publish a receipt (`windows-handoff`:
GitHub run, attempt, artifact id, sha256 digest and the build identity) instead of
copying ~450 MB through Forgejo; release-publish fetches those exact bytes from GitHub
and re-verifies the run, the attempt's jobs, the artifact binding, the digest and the
identity inside the bytes before anything is published. The signer payload and branch
QA builds are still staged as Forgejo artifacts. The R2 upload, the signing decision
and publication stay on Forgejo; GitHub holds no Okilum secrets for this.
The beta restores two main-scoped caches that `windows-cache` seeds on each push to
main (one entry each, superseded entries pruned): the checked xwin SDK, keyed by the
cargo-xwin version and the Microsoft manifest hash, and the compiled registry
dependencies (`Swatinem/rust-cache`, shared key `beta-windows-v1`), built with the
beta's own `scripts/build-windows-ci.sh` and env. Beta runs never save a cache.
The existing Windows workflow performs one cross-build per PR/main event;
PR artifacts never publish. Main publishes Beta; [release promotion](releases.md)
supports an independently accepted Windows Stable build without rebuilding it.
Windows Stable is signed-only: the promotion gate refuses unsigned Beta artifacts
and does not sign them during promotion.

Public installer URLs:
- https://updates.befeast.com/okilum/windows/beta/Setup.exe
- https://updates.befeast.com/okilum/windows/stable/Setup.exe

Every install follows **stable** unless beta was chosen explicitly (#1307), on
both installers: the update-channel preference is separate from the downloaded
installer. Beta is an opt-in: **Settings → Updates and About →
Beta**, which writes `beta` to `%LOCALAPPDATA%\okilum\windows-update-channel`.
No file, or any other value, means stable. QA machines that must follow every
merge write that file before installing.
This explicit preference is retained outside the installation. Promotion uses
identical installer/package bytes and serves `releases.stable.json`; the SDK's
explicit channel setting selects the matching feed. Switching back to stable
never downgrades the current version. A downloaded update is applied only if the
channel the install follows now offers it (#1318): the package is checked against
that channel's feed and recorded in `windows-update-verified`; changing the
channel removes the record, and the next check keeps the package or deletes it.

The SDK handles installer lifecycle arguments before Reader argument parsing.
Checks/downloads run on a background thread, at startup and every 6 hours while
Okilum stays open (#683). Once a package is downloaded, a quiet **Update ready →
Restart** notification appears and stays until it is closed or Restart is chosen;
closed, it does not return for the same package until the next launch.
**Restart to update** stays available in ⋯, About and Settings, where the status
line reads «Update downloaded · restart to install». Restart protects edits and
saves Reader state before asking Velopack to apply after normal shutdown, then
reopens the same vault windows (#1325) or the standalone file.
Download alone never terminates an active Reader. Normal quit and reopen still
applies a pending update.
An offline check leaves the current version intact. Portable diagnostic builds
have no automatic updates; use an installed release for update acceptance.

Installation lives under `%LOCALAPPDATA%\BeFeast.Okilum`, separate from existing
Reader state `%LOCALAPPDATA%\okilum`. No uninstall hook deletes user state or
vaults. The Windows Reader reads, searches and edits notes with native safe
saves. Shaders and third-party notices ship with the app. Beta installers and the
Beta app are currently unsigned: Windows SmartScreen may show “Windows protected
your PC”; verify the official URL, then use **More info → Run anyway** for this
owner-approved preview. Stable requires signed artifacts and separate native
installation/update acceptance; this preview does not establish either gate.

CI restores the previous full beta package to create deltas; the hosted build
reads it from the public feed (`https://updates.befeast.com`) with the same
size and SHA256 checks, so it needs no R2 credentials. Publishing verifies
package sizes/SHA256, uploads packages first and the feed last; failure before
feed publication leaves clients on the previous release. Immutable build metadata
and Setup.exe support exact-build promotion. Failed or older publications cannot
roll the feed back. The optional `OKILUM_WINDOWS_SIGN_TEMPLATE` packager hook is
used for signed packaging; unsigned Beta publication does not establish that it ran.
Stable promotion separately verifies signed metadata and the signer fingerprint.
The unsigned Beta feed relies on HTTPS and the update host; package hashes provide
integrity, not independent publisher authentication.

## Authenticode signing (#1104)

Stable builds are signed with the Certum Open Source code-signing certificate
(subject `CN=Open Source Developer Oleg Kossoy`, SHA-256
`5fe45be3a5ea5207fbc8ab89f7f6edd8412409f3746ff09e4f0a012c2022db0e`, valid until
2027-10-10). Beta stays unsigned. The certificate is for Okilum only; it must not
sign commercially distributed software.

- **Signer:** the `windows-signer` runner on CT 142 runs `scripts/windows/sign.sh`,
  the only signing entry point. It refuses `pull_request` runs. The production backend
  is `certum-ssign`: the pinned `ssign` build (`scripts/windows/ssign.sha256`) signs over
  Certum's HTTPS API. Only the Authenticode digest leaves the host, and Certum
  timestamps it (RFC 3161, `time.certum.pl`).
  `okilum-sign-code` ([sign-code.md](../scripts/windows/sign-code.md)) opens the session
  from the owner's 6-digit SimplySign code. There is no OTP seed, password or PIN on the
  host or in CI.
- **What is signed:** `okilum.exe` and `okilum-sync-supervisor.exe` before packing,
  then every other PE (`Squirrel.exe`/Update.exe, the execution stub, the bundled
  `syncthing.exe`) and `Setup.exe` through Velopack's sign template. Stable 0.1.33094
  carries six signatures. `scripts/windows/verify-signatures.py` checks every
  PE in Setup.exe, the full nupkg and the portable ZIP. Each one needs one valid
  signature, an RFC 3161 timestamp and the pinned signer; one failure stops publication.
  `release.json` and the catalog then record `signed` and `signer_sha256`, and the
  Stable promotion refuses anything else.
- **Session and PIN, measured:** the token never asked for a PIN or password. A login
  needs only the e-mail and the one-time code (pilot 2026-10-10). SimplySign Desktop on
  Linux is not a usable CI client: its PKCS#11 handshake races (2026-10-12), so the
  `certum-pkcs11` backend is kept only as a fallback. An `ssign` access token lives
  1800 s and can be refreshed without a code for less than 3 hours. A refresh at
  +25 min worked; one at +2 h 46 min was refused (2026-10-13). So every signing day
  needs a fresh code from the owner, and no session outlives that day.
- **Quota:** Certum allows 5000 signatures a month. Only promotable builds are signed
  (six each), not every hourly beta.
- **Native check:** `.github/workflows/windows-signature-native.yml` on the GitHub mirror,
  `windows-2022`, no secrets. Dispatch it with the build number, or push any commit to
  `windows-signature-native/<build>`. It downloads the public `release.json`, Setup.exe,
  full nupkg and portable ZIP of that build and checks their hashes. Then
  `scripts/windows/verify-signatures-native.ps1` requires, for every PE, `signtool verify
  /pa /all /v /tw` exit 0 (2, a warning, fails), `Get-AuthenticodeSignature` Valid with
  a timestamper, and the pinned signer SHA-256. Run it for each build before Stable
  promotion.
- **VERSIONINFO:** the numeric `FILEVERSION`/`PRODUCTVERSION` of `okilum.exe` and
  `okilum-sync-supervisor.exe` carry the version they were *compiled* as, e.g.
  `0,1,33094,0`, so file properties show a build instead of `0,1,0,0`. A signed main
  build compiles as its own build N, so the numbers match N. A Stable **re-sign**
  (`windows-diagnostic.yml` with `resign_build`) is different: it signs the exact
  published payload of an earlier build B of the same source and packs it as a new
  build N. Both executables then keep B's VERSIONINFO, like their string `FileVersion`
  and the version the app itself reports; only the package (`sq.version`, the feed,
  Setup.exe) says N. This is deliberate: re-sign never rewrites a binary QA already
  ran, and patching its resources would ship bytes nobody tested. Read a signed
  Stable's file properties as "payload of build B". The native check accepts exactly
  that: FILEVERSION `0,1,N,0`, or `0,1,B,0` with B < N where `builds/B/release.json`
  records the same source as N. It warns, without failing, on `0,1,0,0` (a payload
  compiled before this change, or a build number above 65535, which VERSIONINFO cannot
  hold). Any other value, or executables that disagree, fails the check.

## Owner acceptance on bragi

1. Install build N with Setup.exe. Select Beta in Settings → Updates and About. Open the
   existing vault and document; set a distinct window size and theme.
2. After N+1 publishes, use ⋯ → Check for Updates. Wait for **Update ready**;
   dismiss the toast and verify **Restart to update** remains in About/menu.
   Select Restart: About must show N+1; window/theme/current document survive.
   Repeat with an unsaved edit and a standalone file; failed draft protection
   must keep Okilum open. A second open document window must block Restart
   with a clear instruction, and closing it must permit an explicit retry.
3. Repeat offline: checking shows an error, and the existing app/vault still work.
4. Uninstall through Windows Settings. The vault and Reader user state remain.

Packaging feasibility was tested on Linux with the accepted diagnostic ZIP:
Setup/full/delta/feed in ~4 seconds; delta reconstruction matched all package
members. This does not replace native installation/update acceptance above.

Windows Beta builds the newest main once an hour; manual dispatch of
`windows-release` on main builds immediately. See [release cadence](releases.md).

## Sync supervisor (not active yet)

The package carries `okilum-sync-supervisor.exe` in the application folder (`lib/app`
inside the full package). It is a GUI-subsystem program, so a login task never flashes a
console, and the build refuses a package without it (`scripts/windows/pack.sh`,
`scripts/windows/pe.py`). Nothing starts it: Reader has no Sync on Windows yet (#1029).
When Enable exists it copies the helper out of the application folder to
`<private state>/supervisor/<version>/` (`sidecar::stage`), because Velopack replaces the
application folder on every update and a background process running from it would block
the update and the uninstall. The Beta helper is unsigned, like the Beta app;
signed Stable builds sign it together with `okilum.exe` before packing (see above).
