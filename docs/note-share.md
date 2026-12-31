# Share note (#3997, #4173)

**Share note** publishes the open Markdown note through pomoi and puts a
readable page link on the clipboard. The page links to the original Markdown.

## Where

- Document actions (⋯ in the note header) → **Share note**.
- Command palette: type `share`, `Share note` or `pomoi`.
- Action `reader_note_share::ShareNote`, which can be bound to a key.

Vault notes only: a single-file view or a note linked from outside the vault
shows "Share note is only available for vault notes."

## What is sent

- **Original Markdown** links to the complete note source, including front
  matter and `%%comments%%`. Okilum sends the editor buffer while editing,
  including unsaved text, or the saved file otherwise. No attachments or
  linked notes are uploaded.
- First, a `POST https://pomoi.co/` multipart upload, field `file`, file name
  = the note's own name, `Content-Type: text/markdown; charset=utf-8`,
  `Authorization: Bearer <token>`.
- Header `expire: 30d` and no `private` header: the upload is **public**.
  Anyone with the link can read the note for 30 days. Unlike pasted
  files (`private: true`, `expire: never`, see `paste-upload.md`), a share
  is meant for other people, who have no pomoi sign-in.
- Then a `PUT https://html.me.uk/t/<random-topic>/note.html` with the same
  token and expiry. The topic has 128 random bits, and Okilum copies the
  confirmed page URL. The page uses inline styles and its own Content
  Security Policy. It renders highlights and numbered footnotes with jumps
  within the page. It omits front matter, comments, and block IDs. Images
  and embedded notes appear as labels. Links authored in the note are
  limited to HTTP, HTTPS, and mailto.
- Bare HTML line breaks and balanced, attribute-free text formatting tags
  (`mark`, `sup`, `sub`, `del`, `s`, `ins`, `u`, `kbd`) keep their meaning.
  Other inline tags are omitted and a space separates letters or digits
  that would otherwise run together. Omitted HTML blocks show **HTML block
  not shown**. Their source remains available in **Original Markdown**.
- Notes over 16 MiB are refused before sending. Each request has a 60 s timeout.

## Token

The same token as pasted-file uploads: Settings → Files and images → **pomoi.co
token**, stored in the OS credential store, never in the vault, the
settings file or logs. Without one the command says so and makes no
network request.

## Guarantees

- Nothing runs until the user picks the command; one share at a time.
- Sharing never writes to the vault: the note, its folder and its
  metadata stay as they were, also when the upload fails.
- Success: the link goes to the clipboard and a notice shows it and says
  that anyone with it can read the note for 30 days.
- If publishing the page fails after Markdown was uploaded, the notice says
  so and the clipboard gets the Markdown short link, or the file URL when
  no HTTPS short link is available. The notice still says who can read it
  and for how long.
- When a page request might have succeeded but its answer could not be
  confirmed, Okilum says **Couldn’t confirm the readable page** and copies
  the Markdown link. The readable page may already exist.
- If publishing the Markdown fails, an error notice ends "Nothing was
  changed." The clipboard keeps what it had.
- Logs record only success or the kind of failure, never the link, the
  note path or the token.

## Tests

- `okilum-shell-platform/src/note_share_tests.rs`: a loopback HTTP server
  checks the request (bearer, `expire`, no `private`, multipart file),
  the copied link, HTTP errors, a refused connection, a timeout, no token
  (no request at all) and an unchanged vault; GPUI tests check the
  clipboard.
- `acceptance/share-note-no-token.yaml`: palette → Share note on the rig
  (no credential store) shows the token message.

## Follow-ups

- A choice of visibility and expiry (private link, 7 days, never).
- Revoking a share from Okilum.
