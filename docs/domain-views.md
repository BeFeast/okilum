# Domain views

The Reader's sidebar is the file tree. The Areas tab that listed layout
domains and opened their domain views was removed in #3723; domain views are
used through saved instances such as the one below.

A vault file at `@views/domain.md` overrides the built-in template.

The built-in accepts `domain` (an area) and `context` (optional). A context
scopes the state, log and open task sections. The default value `-` selects
all contexts, including domain-wide records. Inbox items match the lowercase
domain tag exactly. Sources match the projected area. Both sections stay
domain-wide because their lifecycle layers have no context.

## Gardener snapshots

For Health, save an instance as `@views/domain-health.md`:

```yaml
---
type: view
extends: "[[@views/domain]]"
args: {domain: Health}
materialize: true
---
```

Gardener uses the instance filename to publish
`@views/out/domain-health.json`. The instance uses the built-in template or
the vault override. To inspect the JSON that Gardener consumes, run
`okilum-cored view @views/domain-health.md --format json` with the vault
selected. The command reads the vault and emits JSON to standard output.
