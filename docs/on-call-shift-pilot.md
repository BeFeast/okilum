# On-call shift pilot (#22)

Read-only one-shift digest over configured Kubernetes scopes and saved Kibana
sources. Kubernetes uses the typed read adapter and workspace loader; Kibana uses
the internal-search transport and session or OS-stored API keys. Production
changes are not executed in Okilum: suggested `kubectl` targets are copy-only
hints with a post-check via Refresh.

## Entry

Logs → **On-call shift…** opens one window per vault. Configure sources in app
state (`on-call-shift/<vault-scope>.json`); when missing, a generic synthetic
pilot profile is used for local development only.

## Refresh

The operator selects Kubernetes scopes and Kibana bindings, chooses a bounded
window preset, and chooses **Refresh** (or **Stop** to cancel). Each source
reports a timestamp and status: OK, authentication required, unavailable, or
partial. Failed reads produce **unknown** impacts on incident cards, not silent
success.

Kubernetes summaries include ready replica fractions, cumulative restarts,
`OOMKilled`, `Pending` pods, warning events and running images, with explicit
context, region and namespace labels.

Kibana summaries include error signatures, dependency failures, correlation
IDs, promotion markers when configured, and retained partial or failed-shard
quality from `ResultStatus`.

## Incidents and handover

Findings deduplicate into incident cards (service, region, impact, evidence
links, next action). **Copy handover** writes an English shift summary to the
clipboard.

## Tests

Synthetic unit tests live in `crates/okilum-core/src/on_call_shift/tests.rs`.
They cover partial Kibana quality, unavailable Kubernetes, deduplication and
read-only suggested actions. Native GUI acceptance is not part of the synthetic
suite; macOS install smoke remains a separate operator check.