# Bundled Syncthing 2.1.6

Only the packaging builder downloads this pinned runtime. Settings and the
supervisor never download or search PATH for it. `BundleGuard::bundled_runtime`
returns only `Contents/MacOS/syncthing` after outer resource-seal, dedicated nested
signature and signed-byte SHA256 checks. Preparation must retain the returned
provenance bytes and exact digest alongside any private copy/Selection; this API
does not start Syncthing or complete Enable.

## Upstream provenance

- Release: https://github.com/syncthing/syncthing/releases/tag/v2.1.6
- Checksum list: https://github.com/syncthing/syncthing/releases/download/v2.1.6/sha256sum.txt.asc
- Published key: https://syncthing.net/release-key.txt
- Verification procedure: https://syncthing.net/security/#release-signatures
- Pinned primary fingerprint: `FBA2E162F2F44657B38F0309E5665F9BD5970C47`.

The committed published key includes its encryption subkey. The checksum file
has a valid signature by this primary key and a legacy signature whose key
`37C84554E7E0A261E4F76E1ED26E6ED000654A3E` is no longer in the published key file.
Per manager disposition (30 October), verify GPG status records: pinned VALIDSIG
is required, BADSIG/expired/revoked signatures fail, and only that legacy
NO_PUBKEY is expected. No keyserver, new trust or user GPG keyring is used.

`bundle.py verify-upstream` validates the pinned key, signed list and both archive
SHA256 constants. `stage --app APP --arch arm64|amd64` additionally checks the
selected archive digest and thin Mach-O CPU before writing the app. It extracts
only the fixed runtime and upstream LICENSE/AUTHORS/README, not archive paths.
Source is available at the exact v2.1.6 tag and release source tarball recorded in
provenance. Syncthing is MPL-2.0, unmodified; no embedded source modifications.

The common supervisor bundle helper signs this binary before the outer app,
using the existing Developer ID/keychain, hardened runtime and timestamp path;
normal app notarization seals it. The retained app provenance contains both the
upstream and post-signing digest, signature identifier/team and verifier output.
The Intel artifact-only QA route uses the matching amd64 archive and the same
signing operation. Native `check-supervisor-bundle.sh` exercises arm64 staging and
ad-hoc nested signing; release Developer ID/notarization and complete Enable
require separate native delivery receipts. Ad-hoc QA is never accepted by the
production `bundled_runtime` lookup (`signed=false`).

Windows uses `windows_bundle.py`: the archive and executable are pinned to the
same signed v2.1.6 upstream checksum list. The installed payload includes
Syncthing, its MPL notices, source URL and provenance; the portable ZIP retains its
existing no-helper boundary. The signer signs Syncthing alongside the app and
supervisor. `seal` requires every byte before the certificate table to match the
pinned upstream executable, except PE checksum and certificate-directory fields.
Before signing, `prepare-signing` requires the exact upstream executable hash
and body pin, then removes only its existing certificate table and clears those
two fields. The pinned `ssign` backend refuses an already signed PE. Unsigned beta
packaging keeps the pristine upstream file; the signing path seals and verifies
the new publisher signature before publication.
Native preparation independently checks that executable body and the configured
publisher/issuer chain before selecting a staged runtime. The release build
receives `OKILUM_WINDOWS_SIGN_SUBJECT` and `OKILUM_WINDOWS_SIGN_ISSUER_CHAIN` (a JSON
array of RFC2253 intermediate/root subjects, leaf issuer first). Those identities
come from the release configuration; annual leaf renewal does not change policy.

A release that changes the publisher or issuer chain is a two-release transition
(#3317): helper refresh must authenticate the outgoing helper before its Stop,
and that helper must accept the incoming app as its client. Build both releases
with the other side in `OKILUM_WINDOWS_SIGN_TRANSITION_SUBJECT` and
`OKILUM_WINDOWS_SIGN_TRANSITION_ISSUER_CHAIN` (same formats; both or neither,
a half configuration fails the policy): the last outgoing release names the
incoming publisher, the first incoming release names the outgoing one. Without
that, refresh fails closed and the old background task keeps its own Sync.
Helper refresh keeps the selected runtime, which stays signed by the outgoing
publisher: a later release that drops the transition settings rejects that
retained runtime again (fail closed). Keep the transition settings for as long
as installs may still select an outgoing-signed runtime.
The release workflows take the pair from the Forgejo variables
`OKILUM_WINDOWS_SIGN_TRANSITION_SUBJECT` and `_ISSUER_CHAIN` (#3921): the
Windows beta waiter forwards them to the hosted build, which embeds them in the
app and the supervisor. Each build records its policy (`sign-policy.json`,
kept by publication in `builds/<build>/release.json`), and the waiter refuses,
before anything is built, a half pair, a pair naming the build's own policy, or a
publisher or issuer-chain change against the newest beta unless that beta named
the new policy and this build names the old one
(`scripts/windows/sign_policy.py`). So the procedure is: set the transition
variables to the incoming policy and ship one beta (the last outgoing release);
then set the main variables to the incoming policy and the transition variables
to the outgoing one and ship (the first incoming release). A re-sign keeps the
record of the build it re-signs. Betas published before #3921 have no record;
the guard starts with the first recorded one. Stable promotion is not checked:
promote a last outgoing release to Stable before any incoming one, and keep the
incoming transition variables until Stable has an incoming release too.
A prepared runtime is always read through its published selection, never
recomputed from the current `CLIENT_VERSION`. Helper refresh never switches the
selected runtime (Windows has no runtime-update host yet), so a runtime bump keeps
every previous body pin that installs may still select after the new one in
`RUNTIME_PINS` (`crates/okilum-sync-controller/src/sidecar/windows_transition.rs`).
