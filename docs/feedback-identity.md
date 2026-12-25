# Private feedback identity (#2683)

Feedback keeps one random UUID v4 in the app configuration directory's
`okilum/feedback-identity.json`, separately from saved feedback drafts and
rebuildable indexes. A shared file lock serializes first creation and explicit
name changes across app processes. Invalid state is retained and stops Send;
opening or clearing a name never rotates the installation identity.

The optional **Name or GitHub** field is remembered locally. Sending includes
the UUID as the separate multipart `install_id` field and includes the separate
`reporter_name` field only when nonempty. Neither belongs to public system
metadata, the Copy report action or debug output. The form explains which data
are public and which identity fields are sent privately. Names are limited to
128 characters without control characters.

The existing pomoi feedback service accepts these fields after its compatible
server deployment ([pomoi #61](https://git.oklabs.uk/BeFeast/pomoi/issues/61)).
Legacy clients remain supported. Raw values are held only in the private
feedback ledger; no automatic expiry is claimed. The service publishes only an
opaque grouping label: `tester:t<hash8>` when a name is supplied, otherwise
`install:<hash8>`. The HMAC is domain-separated and keyed by the existing service
secret; names and UUIDs are never included in public issue bodies, metadata,
receipts or request logs. The private operator legend associates these aliases
with known reporters. A self-reported name is not an authenticated identity;
different installations are not silently merged based on matching names.

The label prefix distinguishes voluntarily named reports for triage. The
app sends no profile name, email, account identifier or host fingerprint.
Screenshots/video and message text remain explicit public attachments; logs
remain private. Users can clear the remembered name and request deletion of
the private service record using the Privacy page contact.

Acceptance needs exact-source mandatory checks, hosted Mac/Windows mounted form,
multipart and persistence controls with a compiled missing-field negative, and
deployed-service tests using a real isolated database. Final delivery requires
controlled named and anonymous reports from a containing beta, stable labels,
public payload inspection and private ledger reconciliation. Source checks and
publication do not establish installed Mac behavior; verify that on M4 with a
screenshot under the current installation authority.

## Empty reports and default diagnostics (#2744)

Ordinary feedback accepts an empty or whitespace-only message and no title or
reporter name. Send remains available while composing; transport and attachment
work still prevent duplicate submissions. Existing identity, attachment and
storage failures stay visible and preserve the draft. New reports attach the
last 250 diagnostic log lines by default on every OS; users can uncheck the
attachment and recovered drafts keep the user's saved choice. Sprint reports
retain their existing default message and diagnostic collector.

The companion pomoi service accepts absent/empty text and generates
`Feedback from <OS> <version>` for a report with neither a title nor a text
first line. System metadata and the private log attachment are preserved. The
private installation identity and optional remembered name remain unchanged.

## Fast reporting (#2749)

Description comes before the optional remembered name and receives focus when
Feedback opens. Enter in the description sends once; Cmd+Enter on macOS or
Ctrl+Enter on Linux/Windows inserts a newline. Shift+Enter also remains a newline.
These shortcuts are scoped to the description, so editing the name or attachment
limits cannot submit a report. Active IME composition and the 500 ms commit-settle
window consume Enter without sending or altering the candidate. Sending and
attachment work retain the existing duplicate-submission guards.

## Replaying a saved submission

A lost answer does not tell whether the report arrived. When the user sends the
draft again, the same private `report_id` (a random UUID v4) goes along, so that
the server can recognize the repetition (#4135). Nothing is ever sent again
without the user, except the one step described under "A server without IDs".

**The rule.** The ID is created with the draft and saved in it. It stays the same
over retries, app restarts and edits of the text or attachments: until a server
says otherwise, an edited draft is still the same report. It changes only

- after a confirmed report: the next report is a new draft with a new ID;
- when the server answers that the ID can bring no receipt for this draft (409
  or "not recorded" below). The draft stays, the user is told to check the
  tracker, and an explicit Retry sends it as a separate report.

Drafts of older builds have no saved ID. They take the random UUID of their
folder, so all later attempts agree. New drafts name their folder after the ID, and
the folder is renamed with it, so the ID also survives an older build that rewrites
the draft. If the rename fails, such a rewrite costs one more 409 and Retry. A repetition of an attempt that an older
build made cannot be recognized, because that attempt carried no ID.

The ID is separate from the installation ID and is not part of the metadata,
the log, Copy report, an export or debug output. Sprint reports carry none.

**What is sent is what is shown.** The server compares the whole report, so a
retry must also repeat what the app collects itself. The draft records the system
details and the log region (end, size limit and digest, never the text) of the
first attempt. From then on this one selection is what the form and the log panel
show and what Copy report, an export and Retry contain. "Use current details and
log", or unticking the log, drops it: the form shows the current log and system
details again and they are sent. The report has then changed, its ID has not, and
a server that has the first version answers with 409.

If the log no longer has the region, the selection is dropped. Retry, Copy report
and export then release nothing: the form shows the current log and system details
and asks for the action once more. `FeedbackView::report` is the only place that
builds a report and refuses to substitute other lines. Copy Diagnostics in the log
panel stops the same way. A new size limit shows the current log at once. After a failed connection nothing reached a
server, and the next attempt collects both anew.

The user's own attachment choices, the retry deadline and the uncertain state
(#3804) work as before.

**What the server does.** The pomoi intake
([contract](https://git.oklabs.uk/BeFeast/pomoi/src/branch/main/docs/feedback-dispatch.md))
answers a request that carries an ID as follows:

| Answer | Meaning | Feedback |
|---|---|---|
| 201 | new report, or a repetition with the same contents: the first issue | sent |
| 409 `report id already used with different content` | the ID is known with other contents; these were not stored | keeps the draft, new ID |
| 503 `feedback receipt pending` | received, issue not confirmed yet | uncertain, same ID, shows the `Retry-After` time |
| 500 `feedback was not recorded` | no issue confirmed and none will follow | uncertain, new ID |
| 400 `unknown field` | a server from before IDs | sends once more without the ID |
| 503 `reliable feedback is unavailable` | IDs are switched off | sends once more without the ID |

Only a complete JSON answer with exactly this message counts. The same status
code from a proxy, with another text or a broken body, is an ordinary failure and
the ID stays. The ID is removed from error texts before they reach the log.

**A server without IDs.** The last two answers mean that this request was not
stored. The same Send then delivers the report without the ID, as older builds
do. A server that ignores the field files a second issue. The server also forgets
an ID after 90 days. The texts therefore never promise that a retry cannot make a
duplicate, and still ask the user to check the tracker first.

## Shared native contract

The MIT-licensed [oklabs-feedback-wire](../crates/oklabs-feedback-client/wire)
crate is the source of truth for the v1 native contract. It validates private
UUIDs, constructs ordered report fields, binds receipts to the configured issue
tracker and persists retry deadlines as absolute times. Its version identifies
the Rust contract. No additional version field goes to the intake service.

Okilum uses the crate through the asynchronous feedback client. OK Player pins
an identical copy for offline builds and uses its own HTTP encoder. Each app
owns draft storage, video consent and streaming, and the decision to retry.
Keep old drafts readable. When changing the contract, bump the crate version,
update the consumer pin and replay a saved request across the upgrade.
