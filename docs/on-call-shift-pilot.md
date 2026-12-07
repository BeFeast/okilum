# On-call shift pilot (#22)

Read-only one-shift digest over configured Kubernetes scopes and saved Kibana
sources. Kubernetes uses the typed read adapter and workspace loader; Kibana uses
the internal-search transport and session or OS-stored API keys. Production
changes are not executed in Okilum: suggested actions describe manual
investigation steps (pod and container named separately) with a post-check via
Refresh. Okilum does not emit delete or restart command snippets.

## Entry

Logs → **On-call shift…** opens one window per vault. Configure sources in app
state (`on-call-shift/<vault-scope>.json`). The panel has no sources until a
profile is configured. Synthetic sources are available in the test harness.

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
They cover partial Kibana quality, unavailable Kubernetes, deduplication,
promotion binding selection, and read-only suggested actions. Native acceptance
uses the non-publishing `on-call-ui-harness` feature with
`OKILUM_ON_CALL_SYNTHETIC` or `OKILUM_ON_CALL_HARNESS` (`acceptance/on-call-shift.yaml`,
`acceptance/on-call-shift-stop.yaml`). macOS install smoke remains a separate
operator check.
