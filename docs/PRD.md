# Okilum — Product Requirements

**Vault special paths (#2847 / #2844, Oleg 2026-11-12):**
[Special-path conventions](vault-at-conventions.md) reserve `@` for vault roles
and `.` for application state; `_` paths are ordinary visible content. Only
`@index.md` is a folder/project index; Projects create writes that spelling.
Templates default to `@Schema/Templates`; attachments use configured Obsidian
settings, `@Assets/Images` / `@Assets/Files`, or existing root `attachments`.
Agent contract, language and shared-ignore templates use the @ forms only.
Special template branches follow Show hidden files. No automatic rename occurs:
vaults using `_index.md` / `_Assets` lose folder indexes, default templates and
project discovery until their owner renames to @. The first beta's release notes
and tester message must include this warning. Creating a shared Sync policy
from defaults is refused if only `_Schema/stignore.template` exists, with an
instruction to move it to `@Schema/`; existing saved policies and local
`.stignore` stay unchanged so exclusions cannot silently disappear.

**Code operations (#2771, Oleg 2026-11-09):**
[Format, validation and explicit Repair](code-format-repair.md) separates
language-selected source formatting from validation and revision-bound syntax
repair preview/Apply. Invalid never disables Format; unavailable safe operations
retain the exact source and explain why. Reader/MCP stays read-only.

**Context service storage (#2772, Oleg 2026-11-09):**
[Service-file storage](service-file-storage.md) separates an owning Project/Area,
its hidden `.okilum` metadata and its existing T3 workspace. Legacy layouts stay
supported; one shared resolver and metadata notifications preserve source and
identity. Migration is an explicit reviewed plan/Apply with local backup,
journalled recovery and guarded rollback. Live contexts require separate user
Apply; neither installation nor a read performs migration.

Approved at the promotion interview on 2026-09-02. This file is the canonical product
contract for the code. It supersedes the intake idea note, which stays as the origin
record and decision history.

**AI Brain POC extension (2026-09-05):** [scope and acceptance](ai-brain-poc.md)
and [versioned foundation contracts](ai-brain-contracts.md) define the approved
POC phase. The v0 reader below remains read-only; the POC explicitly adds source
editing, durable goal orchestration and connectors. An approved contract is not a
claim that these capabilities are implemented.

**AI Brain alpha extension (2026-09-05):** [one-project scope and acceptance](ai-brain-alpha.md)
define the next phase after the accepted POC: ordinary workspace integration, reusable
goals, saved connectors and exact export, evaluated on a separate halenote copy
with development kept outside the product under test (see [AGENTS.md](../AGENTS.md)).

**Proposed next slice (issue166):** [persisted AI proposals](ai-brain-proposals.md)
records a P1 implementation contract and gated breakdown. It does not enable
provider jobs, canonical enrollment or deployment.

**Reader editing extension (2026-10-04, #354):** [source editing and safe save](reader-source-editing.md) adds explicit desktop source editing to ordinary notes. The v0 reader protocol remains read-only; this approved phase does not require Brain enrollment.

**Single-file viewer extension (2026-10-06, #560):** [quick viewer](single-file-viewer.md) defines document-only startup, lazy folder browsing and explicit vault upgrade.

**Media and Canvas viewers (#2687–#2690, 2026-11-07):**
[Read-only media viewers](media-viewers.md) adds MP3/WAV inline/file playback,
explicit system-player video cards and read-only JSON Canvas cards, edges,
pan/zoom and note navigation. Canvas viewing is now in scope; editing remains
separate. Source files are never modified by these viewers.

**CSV/JSON tables (#2735, decision #1532, 2026-11-06):**
[Read-only data files](data-file-viewer.md) adds virtualized CSV/JSON array tables,
worker sorting/filtering with explicit preview limits, and Open in DuckDB through
an external CLI. No embedded engine, Parquet/.duckdb support or SQL input is added.

**Local JSON Schema inspection (#2994):**
[Project JSON associations and schema inspection](json-schema-viewer.md) adds
explicit project viewer routing, a bounded local Draft 2020-12 subset, declared
field explanations and separate schema violations over existing JSON views.
Source bytes and explicit source editing/Undo are preserved; schema inspection
is read-only, with no network discovery, generated forms or automatic repairs.

**Vault window extension (2026-10-06, #551):** [vault windows](vault-windows.md) defines vault-window selection (Ask every time by default, configurable reuse or new window) and explicit duplicate windows sharing vault resources.

**Sync network policy (2026-11-02, #2047):** [Computer network settings](sync-enrollment.md#computer-network-settings-2047) defaults managed Linux transport to public discovery and encrypted relays, with a per-computer LAN/VPN-only switch and one-time durable migration. External Syncthing network options remain unchanged; first pairing stays within the LAN.

**Direct Sync (#2039/#2040, decisions 2026-10-30 and 2026-11-01):**
[Sync between your computers](sync-enrollment.md) describes the shipped Linux and macOS
flow and unfinished work. Linux and macOS beta 29262 or later support fresh
setup through Settings (#2489). On the existing computer, **Share with another
computer…** → **Share with my computers** shares an ordinary vault; **Add
computer** produces a private, one-computer pairing URL valid for one hour.
On the new computer, **Get notes from another computer** → paste URL → **Connect**;
confirm on the old computer, then choose a vault and a local folder on the new one. A folder containing
files requires the lossless first-Sync review and explicit confirmation below. First pairing requires the same LAN. The bundled runtime prepares
automatically when no existing runtime needs selection, receives the vault and
starts bidirectional Sync. Saved edits and deletions propagate. No account,
Okilum service or required hub participates; the former service/passkey desktop
flow is superseded ([#2049](https://git.oklabs.uk/BeFeast/okilum/issues/2049)).

Managed peers keep explicit authenticated Syncthing TCP/QUIC addresses alongside
`dynamic`. Public discovery/relays are on by default; **Only local network and
VPN** changes the selected managed connection on this computer (#2047), preserving
explicit addresses. External Syncthing reuse requires identity/path inspection
and explicit consent; its lifecycle and network settings remain external.
Two computers need no server. An optional always-on Linux Okilum computer can
receive through the same flow and hold another trusted copy; plain Syncthing
peers require explicit Syncthing configuration. A receiver's Okilum-managed
Syncthing marks the computer that shared the vault as its introducer once the vault
is bidirectional, so it also syncs directly with every computer that one shares the
vault with; those computers must still accept it (#2589). [Headless installation and plain-peer introducer setup](sync-headless.md)
use the same controller (#2048). [Remove computer](sync-enrollment.md#remove-a-computer-2042) propagates
through authenticated paired/introducer routes (#2042); no device list is stored
in the vault. Removed computers keep their files.
Copied data cannot be recalled, and untrusted-server encryption remains open.

A non-empty new destination shows a [lossless first-Sync preview](sync-first-merge.md)
(#2043): New here, New there, Same and Conflicting. Explicit confirmation merges
the complete union and keeps both differing versions on both computers. Little
path overlap requires an additional warning acknowledgement. A changed revision
invalidates consent; interrupted operations remain visible for explicit recovery.
Unknown non-empty attachment without this completed merge remains refused.
Incoming changes update open reading
and clean editing views. With unsaved edits, a notice preserves local text;
explicit Save or **Keep both versions** saves a separate
`.okilum-conflict-<time>-<random>` copy without replacing the incoming file
(#2486). Linux [in-note conflict review and recoverable decisions](sync-conflicts.md)
(#2044) handle both copy kinds.
[Previous Sync versions](source-history.md#previous-versions-from-sync-2045)
use staggered 30-day history on both managed sides, reconcile existing owned
folders, offer per-computer retention settings and guarded Restore in Note history
and Recover notes (#2045). This is not a backup of every local edit. [Shared ignore policy](sync-enrollment.md#one-shared-ignore-policy-2046)
uses a synced file with a preserved local block (#2046). The Mac walkthrough and
first containing beta are recorded in [#2489](https://git.oklabs.uk/BeFeast/okilum/issues/2489).
Windows uses the installed signed build with its Sync helper and pinned runtime;
portable packages do not contain the helper. Native first-merge acceptance and
beta delivery are recorded in [#2043](https://git.oklabs.uk/BeFeast/okilum/issues/2043).

**Scratch draft archive (#3462).** At startup and daily thereafter Okilum
moves closed empty scratch drafts and drafts inactive for 30 days into
`drafts-archive` in app state. Settings → Reading and editing accepts 1–365 days or
**Never**. Drafts with open windows, editor locks, or pending recovery stay in
place. Recent and the start screen show **Archived drafts (N)**. One Restore
action brings back the original draft and its attachments, with a day's grace
before it is eligible again. Automatic archiving uses a same-volume directory
rename and does not modify the vault.

**System shortcut for scratch drafts (#3473).** `okilum --new-draft` opens a
focused Markdown draft window and starts Okilum if needed. The running app
reuses its existing process. Settings → Shortcuts can enable, change
and disable the system shortcut. On macOS the default is Ctrl+Option+Command+N.
The signed app's background agent also handles the shortcut after Quit once
macOS approves the agent. Until approval, the shortcut works while Okilum is
open. Turning it off unregisters the agent. The Dock menu includes
**New draft**. Linux uses
Ctrl+Alt+N as its requested default. The GlobalShortcuts portal binds a running
session and may assign a different key. If the portal is unavailable, GNOME and
KDE custom bindings can launch Okilum from a stopped state. On Hyprland, Okilum
uses a managed compositor binding so the shortcut can start Okilum. Turning
the shortcut off in Settings or running `okilum --uninstall-data` removes the
managed binding. Linux launchers also offer **New draft** as a desktop action.

**Typed note views extension (2026-10-07, #636):** [typed views and Tasks editing](typed-note-views.md) defines native views over plain Markdown, explicit revision-checked task edits and Undo. The reader/MCP protocol remains read-only.
The app owns the renderer and supported displays and actions, and vaults can supply declarative queries in `type: view` notes under `@views/`.

**Views extension (2026-11-24, #3262):** [declarative views](views.md) adds
`type: view` notes under `@views/` with fenced `view` query blocks validated by
`@Schema/view.schema.json`. The app owns the renderer and the closed set of
displays and revision-bound actions; view definitions execute no code and never
modify canonical notes on their own. The reader/MCP protocol gains the read-only
`run_view` and `validate_view` tools and stays read-only. Bases stays deferred
(§3, §9): Okilum does not read `.base` files. Project records (Decisions,
Reports, Handovers) are built-in view templates that a vault
`@views/project-<tab>.md` can override.

**Remote Log view extension (2026-10-20, #1441):** [vault-scoped Kibana sources](remote-log-view.md)
adds explicit Discover import and bounded remote history in the existing Log view.
Credentials use OS storage; event data stays session-only. The [internal-search protocol](kibana-internal-search.md) (#2388) supports direct
index-pattern sources, optional version discovery and bounded full-window live
reconciliation without PIT. Totals, partial results, timeout and truncation remain
visible beside loaded rows; paging does not imply an immutable server snapshot. Corporate/native live acceptance
and the visibility target remain unproven and cannot be silently substituted.

**Guided Kibana investigation (#2390):** [source, time and scope pickers](kibana-guided-investigation.md)
adds a Logs entry journey, per-source pinned scope fields, typed server/local
chips, independently selectable server/loaded-row counts, honest result status
and credential replacement. Advanced retains the explicit query/import form.
The reader remains read-only; synthetic GPUI tests do not certify native keychain
or corporate deployment compatibility.

**Note aliases (2026-10-23, #1562):** [reserved frontmatter aliases](note-aliases.md)
adds vault-wide wiki resolution and Quick Open matching; declarations are plain
property chips, with existing canonical-path precedence and explicit ambiguity.

**Owned Settings/Feedback windows (2026-10-24, #1582):** [non-modal tools](owned-tool-windows.md)
defines owner-relative positioning, lifecycle, singleton reuse and Esc, with native
Windows ownership and explicit platform limitations.

**Document font settings (2026-10-29, #1836):** Settings → Appearance offers
system font families with previews for note text and code, applied immediately
to Reader, Live Preview, Source, code files and CSV tables. Choices persist in
application settings; unavailable fonts quietly use the embedded Noto Sans /
Cascadia Code defaults. Reset restores both defaults. UI chrome and the independent
color emoji fallback keep their existing typography.

**User keyboard shortcuts (#2626, Oleg 2026-11-06):**
[Keyboard Shortcuts](keyboard-shortcuts.md) adds contextual user overrides in
`keymap.json`, live reload with last-good validation, and a Settings editor with
key recording, conflict/reassignment choices and reset. Displayed shortcut hints
follow the active keymap; OS-reserved combinations may remain unavailable.

**Core-first optional modules (#2091/#2092, 2026-10-31):**
[Settings → Modules](optional-features.md) makes Agents, Second brain, Sync and Logs
opt-in, off by default, with immediate UI/lifecycle changes and no disabled-module
requests. The existing managed Workspace is the Second brain surface; Now remains
separate work in #1927.

**Second brain vault navigation (#3662):** The [Now feed](now-sidebar.md)
opens in the main pane on a fresh vault open. A restart restores the feed or
note. The sidebar is the file tree with Tree and Now controls; a vault with a
lifecycle layout shows its areas and their topics instead, with the tree under
All files. The note location/purpose line was removed in #3723. Temporary navigation leaves the saved tab
choice in place. No note metadata changes are required.

**Image import (#1743, 2026-10-29):** [WebP image paste and import](image-import.md)
defines app-wide conversion, quality and optional original retention, with
native disk/link/Undo acceptance before merge. JPEG XL remains separate.

**Project manager extension (2026-10-21, #1418 / #1415):**
[Project manager chat](project-manager.md) connects an area's explicit T3 binding
to the existing Reader window through `ManagerGateway`. Managers remain in T3;
credentials use OS storage and sends retain durable request identities. Executor
controls, scheduled-task model following and live-server acceptance remain separate.

**Projects dashboard (2026-12-01, #3393 / #3398):** Selecting a T3 project
opens its dashboard. **Files** reveals its folder in the vault tree. This
replaces Board, Decisions, Reports and Handovers tabs. Existing Board files
and record folders remain in the vault without migration.

**Create project folder (#3400):** A project without a vault folder can create
one from the vault layout or link an existing folder. New notes appear together
with the project folder on filesystems that support exclusive publication.
The created folder stays at its path if T3 refuses registration or its reply is
lost. Okilum reads the project again when the registration result is uncertain.
Undo leaves a created folder and its T3 tracking in place. Undo of a link
removes only its T3 tracking.

**Project app views (#1892, variant A, Oleg 2026-11-06):**
[Project records](project-records.md) adds Decisions, Reports and Handovers beside
Board, with Manager on the right. Existing Markdown records remain read-only;
changes begin with an editable contextual Manager draft through **Обсудить в Manager**.

**Manager onboarding (#2653, variant B, Oleg 2026-11-05):**
[Connect manager](manager-onboarding.md) opens T3 Connections and consumes a
copied same-origin pair link on return, with no normal-path pasting or T3 server
change. Technical connection details and manual fallback stay under Details.

**Mac native Manager (#2516 / #2522, Oleg 2026-11-03):**
[Native Mac Manager](macos-native-manager.md) uses the same ProjectView and
WebSocket T3 session as Linux, restores separate OS credentials, and keeps
Open in T3 for the full desktop UI. Board Discuss appends to the visible draft;
first message timing records visible paint. Native Mac acceptance remains
separate from hosted tests and beta publication.

**Linux Manager workspace (2026-10-31, #2098 / #2104):**
[Native chat](project-manager.md#linux-manager-workspace-2098-2104) adds a scoped
thread picker, independent drafts, live WebSocket replies and run status, with a
compact model dropdown. Operational details require explicit Diagnostics.

**Project navigation extension (2026-10-22, #1472 / #1474):**
[Vault projects and application navigation](project-navigation.md) moves app
sections into the app menu, limits the sidebar to vault navigation, and defines
vault-wide project discovery, reversible scoping and the macOS manager webview.
Explicit manager creation retains launch intent and revision-aware registry writes.

**Project Board and compatible Area manifests (2026-10-27/29, #1767, #1859):**
[Native project Board](project-board.md) adds an explicitly bound read-only stage
projection in the center, related-note navigation and draft-only Manager context.
[Board delivery](board-delivery.md) adds an optional read-only platform/channel
summary with exact build/source, independent source health, linked scenarios and
explicit human evidence. Publication, installation and acceptance remain separate.
[Project-note context](board-context.md) adds attention, decisions and exact-build
try notes with draft-only discussion and collapsed next-stage context; current
stage outcome/scope remains in linked notes (Oleg, 2026-10-30).
[TOML manifests](area-manifests.md) prefer TOML with absence-only legacy YAML
fallback. Invalid cards retain precise visible diagnostics beside healthy cards.
Delivery/human acceptance and execution mutations remain separate.

**Live Board (2026-11-01, #2161):** [live repository projection](project-board.md#live-repository-projection-2161)
derives issue membership, PR links and check state from the explicitly bound
Forgejo repository on entry and every at most 30 seconds. Closed unpinned issues
leave automatically; recent merges retain their PR link for 24 hours. Existing
exact-build delivery/scenario and human acceptance gates still govern Can try /
Verified. Manual attention, pins and local cards retain their own sources.

**Board management (2026-10-29, #1862):** [inline authoring](project-board.md#board-management-1862)
creates an empty `board.toml` explicitly and edits project cards and the selected
stage note. Existing boards retain their selected format, revision checks and
atomic writes; this does not convert vault manifests or dispatch executor work.

**Local project onboarding (#2033, path A, Oleg 2026-10-30):**
[Local project start](local-project-start.md) lets any ordinary vault folder,
including its root, become a local project and create an empty Board without
mandatory goal/repository/executor/stage. Local cards use a separate portable
TOML sidecar and explicit manual task state, independent of issue/build evidence.
Verified local T3 Manager binding (#1801) follows in slice 3 and is not claimed
by these local-start slices.

## 1. What Okilum is

A local-first desktop knowledge environment that replaces Obsidian without taking
ownership of the files.

Product pillars, in the order they will be defended when they conflict:

1. Outstanding rendering of Markdown and rich media.
2. Search with the responsiveness and expressive power of an Elasticsearch-class system.
3. Deliberate cross-linking — wikilinks, backlinks, aliases, transclusion, with the
   graph as a derived view rather than a feature.
4. A transparent knowledge layer: raw → wiki → indexes → cited traversal. Vector and
   semantic retrieval only on measured need.
5. A safe multi-device story.

## 2. Canonical data

Feedback's optional reporter and random installation identity follow the
[private feedback identity contract](feedback-identity.md) (#2683). They are app
configuration and private service records, never canonical note metadata.

- Markdown and adjacent media files are canonical, inspectable, portable, and
  editable without Okilum.
- Search indexes, thumbnails, embeddings, graph projections, and caches are **derived**
  and must be rebuildable from the files alone.
- **The v0 reader protocol does not write to your notes.** The JSON-lines ops and
  MCP tools in [PROTOCOL.md](PROTOCOL.md) only read; MCP `read_note` is rendering
  input, never a lossless source. This is a hard constraint, not a phase-one
  simplification, and it is load-bearing for §4.
- **Writing happens only in explicitly approved phases, on an explicit user action.**
  Each phase has its own contract with revision checks and atomic, recoverable
  saves; none of them widens the reader protocol above:
  [source editing and safe save](reader-source-editing.md) (#354),
  [rename / move](reader-source-editing.md#rename--move-ordinary-notes-360) (#360)
  and [link updates on rename / move](reader-source-editing.md#update-links-during-rename--move-440) (#440),
  [Tree selection and explicit batch operations](tree-batch-selection.md) (#2681),
  [Tasks editing](typed-note-views.md) (#636),
  [Board management](project-board.md#board-management-1862) (#1862), and the
  [AI Brain POC](ai-brain-poc.md) (§11). Nothing writes metadata, record IDs or
  identity into notes that the user did not explicitly edit.

## 3. v0 scope

Reader and searcher. Notes changed outside Okilum, in any editor, are picked up by a
file watcher. In-app editing is not part of the v0 reader; it arrived later through
the approved phases listed in §2.

Deferred with triggers, not dropped: plugins, Bases, mobile, web clipping,
automation, semantic retrieval, accessibility on the GPUI stack, and the Depth-1 web
client over the frozen protocol.

## 4. Note identity and link resolution

[Additive special-path compatibility](vault-at-conventions.md) defines `@` alongside
legacy `_`, including index precedence, typed defaults and Markdown asset content.

**Decision (2026-09-02): identity is the path from the vault root.**

A file symlink keeps its vault-relative link path in the file tree.
An inside-vault target is readable and read-only. An outside-vault target
can be read only by explicitly selecting its link in the tree or Quick Open,
or following a document link to it. The opening metadata scan must have
recorded the link's target spelling and the target's file identity, change time
and size for the current vault session. Okilum checks the opened handle against
that record and revalidates it after reading. A same-vault refresh keeps
unchanged entries and revokes changed ones. A new link, redirected link, or
changed target is unavailable until the vault is reopened. The Reader displays
an admitted note read-only with the reason “Linked from outside this vault”.
Quick Open lists unavailable note links by name. A user can copy visible
selected text or use “Remind me” on a selection. Search, graph, backlinks,
previews, exports, agent APIs and MCP continue to treat those links as
unavailable and the warm cache carries no outside source or permissions. Ordinary notes open
without following redirects below the vault root, and inside-vault symlink
reads continue to verify the opened handle against their classified target.

Resolution follows Obsidian's shortest-unique-path rule so existing vaults keep
working. Where Okilum departs from Obsidian: **an ambiguous link is surfaced as
ambiguous.** It is not silently resolved to an arbitrary winner.

The vault this was decided against has 3933 notes, 580 of them (14.6%) sharing a
filename stem with another note across 67 colliding stems — `_index` alone
appears 272 times.

Measured by running both resolvers over all **11 742** wikilink occurrences
actually written in that vault:

| Outcome | Occurrences | |
|---|---|---|
| Same note under both rules | 9 673 | 82.4% |
| Unresolved under both (the link names nothing) | 1 633 | 13.9% |
| **Old opened a different note — it was wrong** | **91** | 0.8% |
| **Old silently picked one of several candidates** | **199** | 1.7% |
| Old opened something for a broken link; now honestly unresolved | 21 | 0.2% |

Total resolved went **up**, 9 752 → 9 889, because fixing qualified-path
resolution recovers more links than surfacing ambiguity costs.

An earlier estimate of "742 ambiguous occurrences" appears in the promotion
notes. That was a cruder proxy — every bare-stem link whose stem collides with
anything — and it overstates the real figure by 3.7×: an exact full path is
unambiguous however many notes end with the same segments, and a qualified link
disambiguates itself. The measured number is 199.

Rejected alternatives, and why:

- **Frontmatter UUID as canonical id.** The most robust answer to renames, moves, and
  sync — and it requires Okilum to write an identity into every one of the user's
  files, which §2 does not allow: approved phases write only what the user
  explicitly edits. Revisit only as its own approved phase.
- **Okilum-owned sidecar identity database.** Survives renames without touching
  files, but introduces authoritative state that can drift from disk and does not
  travel between devices. Rejected as a worse trade than honest path identity.

A **wikilink** is a **suffix of a path**, and it resolves exactly when it names one note
and no other. `[[alpha]]`, `[[notes/alpha]]` and `[[a/b/notes/alpha]]` are
progressively more qualified names for the same note. An exact full path from the
root always wins, since paths are unique. A target starting with `./` or `../` is
resolved against the directory of the note that wrote it — those links say nothing
on their own, and resolving them by suffix would answer with an unrelated note
that happens to end the same way.

Ordinary Markdown document links use **source-relative first** semantics: from
`notes/start.md`, `[Sibling](sibling.md)` chooses `notes/sibling.md` even if
`sibling.md` also exists at the root. Explicit `./` and `../` never use suffix
fallback. Only an absent relative candidate permits exact vault-root, then
unique-suffix compatibility lookup; existing invalid/unreadable entries do not
permit redirection. A leading slash means vault-root, except absolute filesystem paths inside the
open vault normalize to vault-relative identity (#486). Existing outside-vault
files offer explicit Reveal/Copy actions without opening automatically. Obsidian
inline destinations with spaces are accepted when they resolve to existing files.
Wiki shortest-unique/root-exact semantics and aliases remain unchanged.

Document links retain their heading intent across Reader, managed rendered
preview and explicit Source/Live Preview Open link. A missing, duplicate,
unsupported or stale heading cannot silently become a successful note-top
navigation. Reader retains Setext heading support; a limited managed surface
reports its unsupported syntax explicitly. Reader lands block references
(`#^id`, #651) under the same rules; extensionless Markdown inference and
attachment actions remain separate capabilities.
See [the document link contract](document-links.md) for parsing and acceptance.

Consequence accepted: a rename or move made **outside** Okilum breaks links exactly
as it does in any other editor; Okilum surfaces them as unresolved or ambiguous.
A rename / move made **in** Okilum (#360) previews incoming and relative links and,
with #440, offers to update them in the same explicit operation, with a recoverable
journal ([contract](reader-source-editing.md#update-links-during-rename--move-440)).
Tracking renames made outside Okilum remains a separate problem (§10) and must not
be smuggled in as a sidecar.

## 5. Rendering

The target is not "displays some Markdown". The acceptance corpus must cover:

- CommonMark and GFM fundamentals;
- Obsidian wikilinks, embeds/transclusion, callouts, tags, aliases, frontmatter;
- tables, task lists, footnotes, block quotes, nested lists, fenced code with syntax
  highlighting, math, diagrams;
- local and remote images, animated images, SVG, audio, video, PDF;
- links to local files, and safe embedded HTML where deliberately supported;
- large documents and media, incremental updates, selection and copy, find-in-note,
  scrolling, zoom, high-DPI;
- clear fallback for unsupported or unsafe content, without painting diagnostics over
  the document.

Judged on visual quality, correctness, latency, scroll smoothness, memory, CPU/GPU
use, and input behaviour — not appearance alone.

**First acceptance corpus = Oleg's vault, measured 2026-09-05 (3989 notes).** Feature
frequency decides order; anything at zero waits for a trigger. The counts are that
2026-09-05 measurement; the Status column describes the current Reader (#1943):

| Feature | Notes | Status |
|---|---|---|
| tables | 1196 | rendered |
| wikilink aliases `[[a\|b]]` | 980 | rendered |
| task lists | 293 (2699 boxes) | parsed, checkbox rendering to verify |
| callouts `> [!type]` | 111 (warning 79, note 31, info 30, tip 29, success 28, important 20, summary 14, danger 14) | rendered with typed accent and glyph (#46); `[!x]-` / `[!x]+` fold state honoured, session-only ([#651](obsidian-syntax.md)) |
| strikethrough | 87 | rendered |
| math `$…$` / `$$` | 79 real (613 raw `$` hits are shell and prices) | [native inline and display math](live-preview-inline-math.md) in Read and Live Preview; unsupported TeX shows its source with a diagnostic (#1645 / #2596) |
| highlight `==x==` | 60 | rendered as `<mark>` (#47); code spans stay literal |
| heading links `[[a#h]]` | 50 | resolve and land on the heading; a missing or duplicate heading is reported, never a silent note-top open ([document links](document-links.md)) |
| note transclusion `![[note]]` | 37 | `![[note]]` / `![[note#Heading]]` alone on a line expand in Reader, depth 1 (#49); inline, ambiguous and nested embeds stay links; MCP `read_note` keeps the embed as written |
| PDF links | 24 | plain link |
| mermaid | 20 | [rendered diagrams](mermaid.md) in Reader and Live Preview with merman 0.9.2; highlighted-code fallback on failure; Source stays code. Oleg accepted 28.10; real-corpus measurement before Stable ([#1182](https://git.oklabs.uk/BeFeast/okilum/issues/1182)) |
| html tags | 16 | passed through |
| footnotes | 10 | rendered with back-links ([#651](obsidian-syntax.md)) |
| block refs `^id` | 0 | hidden, links land, block embeds ([#651](obsidian-syntax.md)) |
| audio | 0 | MP3/WAV inline and file playback ([media viewers](media-viewers.md), #2687–#2690) |

## 6. Search

Target capabilities: near-instant incremental full-text search; phrase, field, tag,
path, date and Boolean filtering; typo tolerance, stemming, aliases, multilingual
text; deterministic ranking that can explain a match; highlighted snippets and fast
jump-to-match; note, heading, block, frontmatter, link and media-metadata indexing;
incremental watcher updates plus a full rebuild path; optional semantic retrieval that
complements rather than obscures lexical results.

**Decision (2026-09-02): the engine is still not chosen.** `tantivy` is the incumbent,
but it was a spike-level pick. The choice is gated behind corpus and latency acceptance
tests whose bands were written **before** any engine was measured against them — the
same pre-registered-band discipline used for the framework probes.

**Gate result (2026-09-04):** [SEARCH-ACCEPTANCE.md](SEARCH-ACCEPTANCE.md) records
tantivy 0.26 at **22/22 correctness and 6/6 latency PASS**, nothing gray. No alternative
engine was measured, so this clears tantivy against the bar rather than selecting it;
`tantivy` stays in place, and recording the v0 engine choice remains an open decision.

## 7. Framework

**Decision (2026-09-02): GPUI, via `gpui-component` (upstream renamed to `longbridge/gpui-kit` 2026-09-04).** The other three candidates were
eliminated on evidence:

| Candidate | Outcome |
|---|---|
| Qt | Out. Typography judged worst of four; real quality work means leaving `QTextDocument`, making a custom C++ document engine the most expensive path available. |
| Slint | Out. Failed the char-precise selection gate — a row-granular ceiling, proven by probe. |
| Electron | Out of v0 on measured performance: 400–423 MB memory (band: fail ≥300) and 1262 ms first paint (band: fail ≥1000). Retained as the Depth-1 web-client path over the frozen protocol. |
| **GPUI** | **Selected.** Best-of-four cold start (243 ms), no memory regression, and all gating defects repaired. |

**Go confirmed by Oleg 2026-09-05, after two days of daily use on the live vault:**
performance judged excellent, rendering support to be built out (§5 corpus below),
and anything the stack cannot do gets fixed in the vendor and upstreamed. Other
frameworks stay available for isolated surfaces (a separate window) if a case ever
demands it; none is planned. The four measured-open defects from the spike are closed
and three of the fixes are merged upstream (2945/2946/2947); the framework gate is
**closed**, not pending.

Fork posture, binding:

- Double-pin: vendored clone plus `Cargo.lock`.
- Weekly rebase of a deliberately small patch set (Oleg, 2026-09-04: monthly was
  the original posture; the first bump after four days already needed one manual
  conflict resolution, and upstream is active, so the interval is a week).
- **Every vendor patch is upstreamed to `longbridge/gpui-kit`.**
- `gpui-ce` is the tracked exit ramp.
- Accessibility is absent on this stack. Deferred and recorded; not a v0 gate.

Repair cost, measured by Probe 2 (2026-09-02): four open defects closed for **59
insertions / 3 deletions across 3 files**, all under `crates/base`, with **gpui core
untouched** and 726 crate tests passing. Two of the four turned out not to be product
defects at all — one did not reproduce under a corrected test harness, and the frame
pacing was proven pre-existing by an unpatched baseline on the same hardware.

## 8. Constraints

- **No-compromise quality and performance.** Never traded for less development effort.
  A library that fails an acceptance gate is replaced, or the component is built from
  scratch. Gates do not move. Development cost is a tiebreaker between passing
  candidates and nothing more.
- Runtime target: Arch-based Linux first (Omarchy, CachyOS). macOS and Windows later
  by design.
- Derived data must always be rebuildable from the canonical files.
- **Idle means idle.** With no note changing on disk the process must sit at 0% CPU
  and touch nothing under the index. Anything the reader does to the vault (reading
  every note for backlinks, a rebuild) must never register as a change to itself.
  Broken once on the first POC launch (#19: read events counted as writes, index
  rebuilt every 3–6 s at 300% CPU); the watcher test suite now reads a whole vault
  after the watcher is up and asserts silence.

## 9. Non-goals for v0

A Markdown editor as part of the v0 reader (source editing arrived later as the
approved #354 phase, see §2). Plugin API. Canvas editing (read-only Canvas viewing
arrived later, see [media viewers](media-viewers.md)). Bases. Mobile. Web clipping. Vector search.
Cloud sync service. Any feature whose absence is not currently costing something
measurable.

## 10. Still open

- Remaining direct Sync work: untrusted-server encryption
  and native release acceptance (see [the Sync status](sync-enrollment.md)).
  Fleet removal uses the introducer mesh without a device list in the vault;
  common exclusions live in `.okilum/sync-ignore` with preserved local exceptions.
  Managed folders retain 30 days of previous remote versions, restored through
  Note history. Source support does not establish delivery or native acceptance.
- The maximum corpus, document, and media scale, and the performance bounds that go
  with them.
- Which Obsidian dialect features define the first acceptance corpus.
- Whether agent features run in-process, via local CLI, or through the sidecar.
- Tracking renames and moves made outside Okilum (see §4). Okilum's own rename /
  move already updates links (#360, #440).

## 11. AI Brain POC

Okilum carries a thought through task, execution and durable knowledge, removing
manual context transfer between systems. It owns the goal and overall plan while
execution engines own their delegated stages. The selected vertical is inbox →
native conversation → task connector → T3 stage → Markdown outcome/evidence →
notification. [The POC specification](ai-brain-poc.md) defines its scope and the
broader requirements whose sequencing remains open.

The reader-protocol write boundary in §2 continues to hold; this POC is one of the
explicitly approved writing phases listed there. Markdown and adjacent media remain canonical; Todoist remains task
authority during transition. Operational execution state is separate and durable,
not a reconstructible search cache. The new record identities do not migrate v0
path-based notes. Exact source access and revision-aware writes are governed by
[AI Brain contracts v1](ai-brain-contracts.md), separately from the existing reader
wire protocol.

## 12. AI Brain indexed retrieval and reviewed context

The next additive AI Brain milestone supplies automatic rebuildable Markdown
indexing, lexical and measured embedding-based retrieval, reviewable bounded
context consumed by T3, and AI context export with original-source provenance.
[Indexed retrieval and reviewed context](ai-brain-retrieval-context.md) defines
the authority, freshness, goal-isolation and acceptance boundaries. This extends
the explicitly approved AI Brain phase; vector search remains outside v0.
