# markdown-rs: consume ordinary byte runs

Reader parses Markdown with markdown-rs 1.0.0 through GPUI Kit's text view.
On long, prose-heavy notes, the tokenizer repeatedly dispatches states that
consume one byte and return to the same state. The local patch consumes the
entire run in that state. It stops at the current feed boundary, a line
ending, a tab, or a marker recognized by the active inline grammar. It
updates the same byte and column offsets and retains the same previous byte.
The normal state dispatch still handles virtual whitespace, line endings,
markers, and the end of the feed.

The crate comes from the checksum-pinned crates.io archive and the patch and
resulting tree are verified by `scripts/markdown-parsers-setup.py`. The root
workspace and the vendor text-view tests both select the patched parser.

The code belongs to [wooorm/markdown-rs](https://github.com/wooorm/markdown-rs).
The change works at the tokenizer level and can be proposed upstream with
the CommonMark and GFM suites and a plain-prose benchmark. Drop the local
diff when the workspace can pin an upstream release that includes the
optimization.
