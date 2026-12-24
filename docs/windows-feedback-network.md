# Windows Feedback transport (#1667)

Feedback uses `okilum-http` for client policy while retaining its multipart
payload, timeouts, no-redirect policy and public endpoint. Windows explicitly
selects reqwest's SChannel/native-TLS backend, which validates against the OS
certificate store. Bundled rustls roots remain the policy on other platforms.
No certificate or hostname verification is disabled.

Windows proxy discovery uses the current user's Internet settings and resolves
PAC/WPAD through WinHTTP for the request URL. Explicit proxy environment variables
retain their previous precedence; system bypass rules and NO_PROXY are honored.
PAC fetching does not automatically authenticate with Windows credentials. An
explicit PAC resolution failure stops with an error rather than silently bypassing
corporate routing; unavailable WPAD may use the configured static/direct policy.
Integrated NTLM/Kerberos proxy authentication is not implemented; an authentication
challenge is reported rather than silently using the user's login.

The UI reports a short certificate/proxy/timeout/HTTP cause and preserves the draft.
The existing bounded diagnostic log records the full error chain. Only failures
before delivery is possible (such as a DNS, TCP or TLS connection failure)
allow one attempt at `https://feedback.befeast.com/api/feedback/okilum`.
A lost response or interrupted upload leaves delivery uncertain (#3804).
The reporter must check the tracker before explicitly retrying. A 429 with
a valid Retry-After blocks another attempt on that draft until the deadline,
including after restart. Both delta-seconds and HTTP dates are capped at one
hour from receipt. Invalid or expired headers and legacy deadlines more than
an hour ahead permit immediate manual retry. Expiry never triggers a background
send. Any HTTP rejection, malformed receipt, invalid issue link or local
payload error stops
without fallback. A received HTTP 201 also stops automatic retries when its
receipt body is interrupted, because the server may already have created the
issue; the UI states that acceptance could not be confirmed. Each attempt rebuilds multipart from the retained report;
streaming attachments are reopened rather than replaying a consumed body. Async
reqwest runs inside the existing background send operation so an early HTTP
rejection remains authoritative while a video is uploading; video bytes are
streamed from disk, and local file-read failures never trigger fallback. The
same 201/issue-link validation applies to both addresses. Only the successful
local attempt sets the UI delivery host and diagnostic delivery endpoint; these
cannot be supplied by the server. No infrastructure change is made by the app.

On all platforms, Feedback keeps the latest two committed revisions per
draft and the individual and composed screenshots those revisions reference.
Cleanup runs after durable publication and during discovery. Discovery retains
the ten most recently sent reports by final revision modification time.
Unsent drafts never expire. If a revision cannot be read or validated, cleanup
leaves that directory intact for recovery. Video selections refer to external
files that cleanup never touches.

The tester subsequently updated successfully through About, so updater changes
are deferred. Velopack 1.2.161 has no agent injection point in HttpSource, but its
public UpdateSource extension permits a future transport change without forking
Velopack or replacing its checksum/install/restart logic.

Native acceptance uses an isolated Windows VM with a temporary test CA in the
current-user Root store, an inspecting proxy for the Feedback host, cleared proxy
environment variables and a controlled HTTP receipt. Negative controls remove
trust or use the old bundled-root/environment-only policy. Positive controls prove
static system proxy and PAC routing and capture the production client's User-Agent.
Mocks cover primary success, connection fallback, lost responses without replay,
invalid receipts without fallback and the two-attempt maximum. No valid test
payload is sent to either public endpoint. Application before/after evidence must distinguish fixture delivery from the real
Feedback service and retain the source/artifact identity. Rollback removes the
fixture, trust, proxy configuration and test application state. This document is
a test plan and design record, not a claim of native acceptance.

## Merge acceptance disposition (2026-10-25)

Manager583de9ee removed the isolated corporate native repro as a premerge
condition because this PR changes only Feedback, not install/update. Its first
probe remained unestablished; the native report stays BLOCKED and harness issue
#1673 follows #1663 during daytime. No further overnight VM attempt is authorized.

Merge requires existing required CI and review/disposition, plus production async
client GET-only controls to `https://pomoi.co/healthz` and
`https://feedback.befeast.com/healthz`, each exactly HTTP200 on hosted Linux,
macOS and Windows. The `okilum-http-health` dispatch of `.github/workflows/windows-native.yml` retains exact-source
receipts and also runs the loopback-only production Feedback model regressions.
The health probe never POSTs to a public endpoint. Windows exercises SChannel and
system proxy policy; Linux/macOS exercise their unchanged production TLS policy.
This proves public reachability on those runners, not corporate TLS inspection.
After merge, real corporate acceptance belongs to the Windows tester via Oleg;
Oleg uses ordinary Feedback on his Mac. No agent message to testers is implied.

## Feedback follow-up (#1667, November 2026)

The OS-trust/proxy transport and transport-only fallback above are already merged
in #1668. The follow-up preserves them and makes failures actionable: certificate
errors point to the Windows root store, proxy discovery errors to Windows Proxy
settings/PAC, HTTP 407 to the integrated-authentication limitation, and connection
or HTTP 403 failures to connection/VPN and IT's HTTPS policy. The UI names the
attempted host and `%LOCALAPPDATA%\okilum\reader-diagnostic.log`, retaining the
draft and the existing full-chain diagnostic sink. Attachment-limit and invalid
receipt messages retain their own causes.

The `windows-native.yml` dispatch with `package=okilum-http` now also runs
`feedback_controls.ps1` against `feedback_proxy.py`. This imports a temporary
root into **CurrentUser/Root** on an ephemeral hosted Windows runner and invokes
the real async Feedback model in a fresh process for every control. The fixture
accepts only loopback or reserved `feedback.okilum.test`, never forwards, checks
multipart and User-Agent, and returns a controlled receipt. No public POST or
GUI install/update is involved.

Controls require an actual CONNECT and untrusted-certificate error before root
import, trusted direct delivery, rejection by the legacy bundled-root client,
failure of the legacy direct policy on the reserved host, then delivery through
per-protocol static system proxy and PAC. Proxy authentication and policy-block
controls require visible, actionable errors. Every probe must report one executed
test, and request receipts prove routing and payload observations. Without the
follow-up, the actionable-error assertions fail. The script restores proxy/env
settings and removes its own root in `finally`; artifacts exclude private keys.
Receipts record the exact source SHA. These checks establish the isolated fixture
behavior; acceptance on Ivan's corporate laptop remains separate.
