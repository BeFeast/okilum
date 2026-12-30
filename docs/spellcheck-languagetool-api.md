# LanguageTool API: what the suggestion popup can show (#3947)

Okilum checks spelling through LanguageTool's `/v2/check` form API (#3919).
This note records which parts of LanguageTool's own suggestion card the API
supports, checked against the official documentation on 2026-12-16.

Sources:

- [Public HTTP API](https://dev.languagetool.org/public-http-api): names one
  endpoint, `https://api.languagetool.org/v2/check`, and asks clients not to
  call "any other endpoints you might find in the homepage's HTML code or
  elsewhere".
- [JSON API reference](https://languagetool.org/http-api/swagger-ui/#/default)
  ([spec](https://languagetool.org/http-api/languagetool-swagger.json)):
  five operations, `POST /check`, `GET /languages`, `GET /words`,
  `POST /words/add`, `POST /words/delete`. The spec says that "any parameters
  or outputs not part of this documentation are internal and must not be
  relied on".
- [Proofreading API (Premium)](https://languagetool.org/proofreading-api):
  grammar, style and spelling checks, rule disabling, and the personal
  dictionary.

## `/v2/check` match fields

| Field | In the API | Used by Okilum |
|---|---|---|
| `message` | required; "Message about the error displayed to the user" | popup message |
| `shortMessage` | optional | popup message when `message` is empty |
| `replacements[].value` | required, may be empty | one item per replacement (up to 5), one click replaces |
| `rule.category.name` | `rule.category` with `id` and `name`, "a short description of the category" | popup heading, e.g. "Possible Typo" |
| `rule.id`, `rule.issueType` | `id` required; `issueType` is "Uncategorized" for some languages | Ignore key (`rule.id`); not shown |
| `rule.description`, `rule.urls`, `context`, `sentence` | available | not shown |

The recorded answer of api.languagetool.org in
`crates/okilum-core/tests/fixtures/languagetool/data-markup.json` has
`"category": {"id": "TYPOS", "name": "Possible Typo"}` for a misspelling.
LanguageTool's own card titles that case "Spelling"; Okilum shows the name
the API sends.

## Ignore

LanguageTool has no API call for "ignore this match". Okilum's Ignore is
local: it hides that rule on that word, in every note and in Read and Edit
mode, until Okilum quits. It is kept in memory only, is never written to disk
and sends nothing to LanguageTool. A permanent "add to dictionary" would use
`/words/add` (it takes the account's `username` and `apiKey` and stores the
word with LanguageTool);
it is left out of #3947.

## Paraphrase: ruled out

LanguageTool's card has a Correct / Paraphrase switch with AI-generated
rewrites of the sentence. The public API has no paraphrase, rephrase or
rewrite operation: the five operations above are the whole API, and the
Premium Proofreading API page lists checks, rule disabling and the
dictionary only. Paraphrasing is offered as a separate product on
languagetool.org, not as an API. The endpoint the browser add-on uses is
internal, and the public API page tells clients not to call such endpoints.
The popup therefore has no Paraphrase mode. If LanguageTool documents a
rewrite endpoint later, it needs its own issue: it would send whole
sentences for a new purpose.

## The popup

Read mode (left-click or right-click on an underlined word) and Edit mode
(right-click or Alt+Enter at the caret) show, from top to bottom: the
category, the message, the replacements (or "No suggestions"), and Ignore.
Scenario: `acceptance/spelling-suggestion-popup.yaml`.
