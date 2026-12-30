//! The MCP adapter, driven as a real client would: spawn the binary, speak
//! JSON-RPC over its stdin/stdout, read the answers.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// Every test spawns its own server over its own vault. Keyed on a counter as
// well as the pid: cargo runs these in parallel threads of one process, and a
// shared directory would have them wiping each other's vault mid-scan.
static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn fixture() -> PathBuf {
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!("okilum-mcp-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("notes")).unwrap();
    fs::create_dir_all(root.join("dup")).unwrap();
    fs::write(
        root.join("demo.md"),
        "# Demo\n\nLinks [[alpha]] and [[notes/alpha]]. The zarquon device.\n",
    )
    .unwrap();
    fs::write(
        root.join("notes/alpha.md"),
        "---\ntitle: Alpha\ntags: [widget]\n---\n\n# Alpha\n\nback to [[demo]]\n",
    )
    .unwrap();
    fs::write(root.join("dup/alpha.md"), "# Other alpha\n").unwrap();
    root
}

struct Client {
    child: std::process::Child,
    reader: BufReader<std::process::ChildStdout>,
    next_id: u64,
}

impl Client {
    fn spawn(vault: &PathBuf) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_okilum-cored"))
            .args(["mcp", "--vault"])
            .arg(vault)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn okilum-cored");
        let reader = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            reader,
            next_id: 1,
        }
    }

    fn spawn_with_state(vault: &PathBuf, state: &std::path::Path) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_okilum-cored"))
            .args(["mcp", "--vault"])
            .arg(vault)
            .arg("--state-dir")
            .arg(state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn okilum-cored");
        let reader = BufReader::new(child.stdout.take().unwrap());
        Client {
            child,
            reader,
            next_id: 1,
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).expect("read reply");
        let v: Value = serde_json::from_str(&line)
            .unwrap_or_else(|e| panic!("reply is not JSON ({e}): {line:?}"));
        assert_eq!(v["jsonrpc"], "2.0");
        assert_eq!(v["id"], id, "reply id must match request id");
        v
    }

    fn notify(&mut self, method: &str) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{}", json!({"jsonrpc": "2.0", "method": method})).unwrap();
        stdin.flush().unwrap();
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let r = self.call("tools/call", json!({"name": name, "arguments": args}));
        assert!(
            r.get("error").is_none(),
            "tool call must not be an RPC error: {r}"
        );
        r["result"].clone()
    }

    fn tool_json(&mut self, name: &str, args: Value) -> Value {
        let res = self.tool(name, args);
        assert_ne!(res["isError"], true, "tool reported an error: {res}");
        let text = res["content"][0]["text"].as_str().expect("text content");
        serde_json::from_str(text).expect("tool text is JSON")
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn handshake_then_tools_list() {
    let v = fixture();
    let mut c = Client::spawn(&v);
    let init = c.call("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}));
    assert_eq!(init["result"]["serverInfo"]["name"], "okilum");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    c.notify("notifications/initialized");

    let list = c.call("tools/list", json!({}));
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    for expected in [
        "list_notes",
        "search",
        "read_note",
        "read_source",
        "note_outline",
        "read_fragment",
        "render_note",
        "note_blocks",
        "backlinks",
        "resolve_link",
        "explain_hit",
        "propose_edit",
        "list_proposals",
        "proposal_status",
        "write_source",
    ] {
        assert!(
            names.contains(&expected),
            "missing tool {expected}: {names:?}"
        );
    }

    let tools = list["result"]["tools"].as_array().unwrap();
    let find_tool = |name: &str| {
        tools
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    };
    let read_note_desc = find_tool("read_note")["description"]
        .as_str()
        .unwrap()
        .to_lowercase();
    assert!(
        read_note_desc.contains("display") && read_note_desc.contains("read_source"),
        "read_note description must point to read_source for editing: {read_note_desc}"
    );
    assert_eq!(
        find_tool("read_source")["inputSchema"]["required"],
        json!(["path"])
    );
    assert_eq!(
        find_tool("note_outline")["inputSchema"]["required"],
        json!(["path"])
    );
    assert_eq!(
        find_tool("read_fragment")["inputSchema"]["required"],
        json!(["address"])
    );
}

#[test]
fn a_notification_gets_no_reply_and_the_next_call_still_works() {
    // If the server answered notifications, the client's next read would get
    // the wrong message. Prove the stream stays aligned.
    let v = fixture();
    let mut c = Client::spawn(&v);
    c.notify("notifications/initialized");
    let r = c.call("ping", json!({}));
    assert!(r["result"].is_object());
}

#[test]
fn search_and_explain_through_mcp() {
    let v = fixture();
    let mut c = Client::spawn(&v);
    let hits = c.tool_json("search", json!({"query": "zarquon"}));
    assert_eq!(hits[0]["path"], "demo.md");

    let ex = c.tool_json(
        "explain_hit",
        json!({"query": "zarquon", "path": "demo.md"}),
    );
    assert!(ex["explanation"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("zarquon"));
    let none = c.tool_json(
        "explain_hit",
        json!({"query": "zarquon", "path": "dup/alpha.md"}),
    );
    assert!(none["explanation"].is_null());
}

#[test]
fn resolve_link_never_silently_picks_a_winner() {
    let v = fixture();
    let mut c = Client::spawn(&v);
    let amb = c.tool_json("resolve_link", json!({"target": "alpha"}));
    assert_eq!(amb["kind"], "ambiguous");
    assert_eq!(amb["candidates"].as_array().unwrap().len(), 2);
    let ok = c.tool_json("resolve_link", json!({"target": "notes/alpha"}));
    assert_eq!(ok["kind"], "resolved");
    assert_eq!(ok["path"], "notes/alpha.md");
    let no = c.tool_json("resolve_link", json!({"target": "nothing-here"}));
    assert_eq!(no["kind"], "unresolved");
}

#[test]
fn read_note_rewrites_links_and_backlinks_mark_ambiguity() {
    let v = fixture();
    #[cfg(unix)]
    let _outside = {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("private.md");
        fs::write(&target, "# Private\n\noutsidequartz").unwrap();
        std::os::unix::fs::symlink(target, v.join("linked.md")).unwrap();
        outside
    };
    let mut c = Client::spawn(&v);
    let src = c.tool("read_note", json!({"path": "demo.md"}));
    let text = src["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("okilum://ambiguous/alpha"), "{text}");
    assert!(text.contains("okilum://open/notes/alpha.md"), "{text}");

    let bl = c.tool_json("backlinks", json!({"path": "notes/alpha.md"}));
    let from_demo: Vec<&Value> = bl
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["path"] == "demo.md")
        .collect();
    assert_eq!(from_demo.len(), 1, "one backlink per (source, line): {bl}");
    // The same line names notes/alpha.md precisely, so the mark is cleared.
    assert_eq!(from_demo[0]["ambiguous"], false);

    #[cfg(unix)]
    {
        let linked = c.tool("read_note", json!({"path": "linked.md"}));
        assert_eq!(linked["isError"], true, "{linked}");
        assert!(!linked.to_string().contains("outsidequartz"));
        let control = c.tool_json("search", json!({"query": "zarquon"}));
        assert_eq!(control[0]["path"], "demo.md");
        let hits = c.tool_json("search", json!({"query": "outsidequartz"}));
        assert_eq!(hits.as_array().map(Vec::len), Some(0), "{hits}");
    }
}

#[test]
fn a_bad_query_is_a_tool_error_not_a_crash_and_not_nonsense() {
    let v = fixture();
    let mut c = Client::spawn(&v);
    let res = c.tool("search", json!({"query": "nosuchfield:zarquon"}));
    assert_eq!(res["isError"], true, "{res}");
    let msg = res["content"][0]["text"].as_str().unwrap();
    assert!(msg.contains("nosuchfield"), "{msg}");
    // and the server is still alive afterwards
    let r = c.call("ping", json!({}));
    assert!(r["result"].is_object());
}

#[test]
fn unknown_method_is_a_proper_rpc_error() {
    let v = fixture();
    let mut c = Client::spawn(&v);
    let r = c.call("resources/list", json!({}));
    assert_eq!(r["error"]["code"], -32601);
}

fn sha256_rev(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

fn rich_fixture() -> (PathBuf, Vec<u8>, Vec<u8>, Vec<u8>) {
    let root = fixture();
    fs::create_dir_all(root.join("Заметки")).unwrap();

    // BOM + YAML frontmatter (with a `# comment`) + CRLF + duplicate headings +
    // ^id on paragraph + ^id on table (marker on next line) + ^id on table (marker after blank line) +
    // fenced code block with fake heading & fake ^id.
    let rich_bytes: Vec<u8> = [
        b"\xEF\xBB\xBF".as_slice(),
        b"---\r\n# yaml comment is not a heading\r\ntitle: Rich\r\n---\r\n\r\n",
        b"# Top\r\n\r\n",
        b"Intro paragraph with [[notes/alpha]] link.\r\nsecond line ^para-1\r\n\r\n",
        b"## Part A\r\n\r\n",
        b"### Details\r\n\r\n",
        b"Part A details.\r\n\r\n",
        b"## Part B\r\n\r\n",
        b"### Details\r\n\r\n",
        b"Part B details.\r\n\r\n",
        b"## Repeat\r\n\r\nFirst repeat.\r\n\r\n",
        b"## Repeat\r\n\r\nSecond repeat.\r\n\r\n",
        b"| Col A | Col B |\r\n| --- | --- |\r\n| 1 | 2 |\r\n^tbl-next\r\n\r\n",
        b"| X | Y |\r\n| --- | --- |\r\n| 3 | 4 |\r\n\r\n^tbl-blank\r\n\r\n",
        b"```md\r\n# Fake Heading\r\nNot a block ^fake-id\r\n```\r\n",
    ]
    .concat();
    fs::write(root.join("rich.md"), &rich_bytes).unwrap();

    let cyrillic_bytes = "# Заголовок\n\nТекст с [[demo]] ссылкой ^cyr-1\n"
        .as_bytes()
        .to_vec();
    fs::write(root.join("Заметки/Привет мир.md"), &cyrillic_bytes).unwrap();

    let invalid_utf8_bytes = vec![0x23, 0x20, 0xFF, 0xFE, 0x0A, 0x80, 0x81];
    fs::write(root.join("broken.md"), &invalid_utf8_bytes).unwrap();

    (root, rich_bytes, cyrillic_bytes, invalid_utf8_bytes)
}

#[test]
fn read_source_preserves_exact_bytes_revisions_cyrillic_and_invalid_utf8() {
    let (v, rich_bytes, cyrillic_bytes, invalid_utf8_bytes) = rich_fixture();
    #[cfg(unix)]
    let _outside = {
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("secret.md");
        fs::write(&target, "# Secret\n\noutside-secret-payload").unwrap();
        std::os::unix::fs::symlink(&target, v.join("escape.md")).unwrap();
        outside
    };
    let mut c = Client::spawn(&v);

    // 1. Frontmatter + BOM + CRLF + untouched wikilinks
    let rich = c.tool_json("read_source", json!({"path": "rich.md"}));
    assert_eq!(rich["path"], "rich.md");
    assert_eq!(rich["revision"], sha256_rev(&rich_bytes));
    assert_eq!(rich["media_type"], "text/markdown");
    let decoded = STANDARD
        .decode(rich["content_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(decoded, rich_bytes);
    assert_eq!(
        rich["text"].as_str().unwrap().as_bytes(),
        rich_bytes.as_slice()
    );
    assert!(rich["text"].as_str().unwrap().contains("[[notes/alpha]]"));
    assert!(rich["text"].as_str().unwrap().contains("\r\n"));

    // 2. Cyrillic file name
    let cyr = c.tool_json("read_source", json!({"path": "Заметки/Привет мир.md"}));
    assert_eq!(cyr["path"], "Заметки/Привет мир.md");
    assert_eq!(cyr["revision"], sha256_rev(&cyrillic_bytes));
    assert_eq!(
        STANDARD
            .decode(cyr["content_base64"].as_str().unwrap())
            .unwrap(),
        cyrillic_bytes
    );
    assert_eq!(
        cyr["text"].as_str().unwrap().as_bytes(),
        cyrillic_bytes.as_slice()
    );

    // 3. Invalid UTF-8 file: exact bytes in base64, no `text` field
    let broken = c.tool_json("read_source", json!({"path": "broken.md"}));
    assert_eq!(broken["path"], "broken.md");
    assert_eq!(broken["revision"], sha256_rev(&invalid_utf8_bytes));
    assert_eq!(broken["media_type"], "text/markdown");
    assert_eq!(
        STANDARD
            .decode(broken["content_base64"].as_str().unwrap())
            .unwrap(),
        invalid_utf8_bytes
    );
    assert!(
        broken.get("text").is_none(),
        "invalid UTF-8 must omit `text`: {broken}"
    );

    // 4. Missing path -> not_found
    let missing = c.tool("read_source", json!({"path": "does-not-exist.md"}));
    assert_eq!(missing["isError"], true, "{missing}");
    assert!(
        missing["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not_found"),
        "{missing}"
    );

    // 5. Paths outside the vault are rejected
    for bad in ["../outside.md", "/etc/passwd", "notes/../../etc/passwd"] {
        let res = c.tool("read_source", json!({"path": bad}));
        assert_eq!(res["isError"], true, "must reject {bad}: {res}");
    }
    #[cfg(unix)]
    {
        let escaped = c.tool("read_source", json!({"path": "escape.md"}));
        assert_eq!(escaped["isError"], true, "{escaped}");
        assert!(!escaped.to_string().contains("outside-secret-payload"));
    }
}

#[test]
fn note_outline_and_read_fragment_cover_headings_duplicates_blocks_and_cyrillic() {
    let (v, rich_bytes, cyrillic_bytes, _) = rich_fixture();
    let mut c = Client::spawn(&v);

    let outline = c.tool_json("note_outline", json!({"path": "rich.md"}));
    assert_eq!(outline["path"], "rich.md");
    assert_eq!(outline["revision"], sha256_rev(&rich_bytes));

    let headings = outline["headings"].as_array().unwrap();
    let heading_texts: Vec<&str> = headings
        .iter()
        .map(|h| h["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        heading_texts,
        vec!["Top", "Part A", "Details", "Part B", "Details", "Repeat", "Repeat"],
        "fenced code heading and YAML comment must not appear: {headings:?}"
    );
    assert_eq!(headings[0]["level"], 1);
    assert_eq!(headings[1]["level"], 2);
    assert_eq!(headings[2]["level"], 3);

    // Every heading address must be unique and round-trip through read_fragment
    // to the exact byte slice in rich_bytes.
    let mut seen_addrs = std::collections::BTreeSet::new();
    for h in headings {
        let addr = h["address"].as_str().unwrap();
        assert!(seen_addrs.insert(addr.to_owned()), "duplicate addr: {addr}");
        let range = h["byte_range"].as_array().unwrap();
        let start = range[0].as_u64().unwrap() as usize;
        let end = range[1].as_u64().unwrap() as usize;
        assert!(start < end && end <= rich_bytes.len(), "{h}");

        let frag = c.tool_json("read_fragment", json!({"address": addr}));
        assert_eq!(frag["kind"], "resolved", "{frag}");
        assert_eq!(frag["path"], "rich.md");
        assert_eq!(frag["revision"], sha256_rev(&rich_bytes));
        assert_eq!(frag["byte_range"], json!([start, end]));
        let frag_bytes = STANDARD
            .decode(frag["content_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(frag_bytes, &rich_bytes[start..end], "for {addr}");
        assert_eq!(frag["text"].as_str().unwrap().as_bytes(), frag_bytes);
    }

    // Disambiguated duplicate headings distinguish Part A vs Part B and Repeat 1 vs Repeat 2.
    let details_a = c.tool_json(
        "read_fragment",
        json!({"address": headings[2]["address"].as_str().unwrap()}),
    );
    assert!(details_a["text"]
        .as_str()
        .unwrap()
        .contains("Part A details."));
    assert!(!details_a["text"]
        .as_str()
        .unwrap()
        .contains("Part B details."));

    let details_b = c.tool_json(
        "read_fragment",
        json!({"address": headings[4]["address"].as_str().unwrap()}),
    );
    assert!(details_b["text"]
        .as_str()
        .unwrap()
        .contains("Part B details."));
    assert!(!details_b["text"]
        .as_str()
        .unwrap()
        .contains("Part A details."));

    let repeat_1 = c.tool_json(
        "read_fragment",
        json!({"address": headings[5]["address"].as_str().unwrap()}),
    );
    assert!(repeat_1["text"].as_str().unwrap().contains("First repeat."));
    assert!(!repeat_1["text"]
        .as_str()
        .unwrap()
        .contains("Second repeat."));

    let repeat_2 = c.tool_json(
        "read_fragment",
        json!({"address": headings[6]["address"].as_str().unwrap()}),
    );
    assert!(repeat_2["text"]
        .as_str()
        .unwrap()
        .contains("Second repeat."));
    assert!(!repeat_2["text"].as_str().unwrap().contains("First repeat."));

    // Blocks: paragraph ^para-1, table with next-line ^tbl-next, table with blank-line ^tbl-blank.
    let blocks = outline["blocks"].as_array().unwrap();
    let block_ids: Vec<&str> = blocks.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(
        block_ids,
        vec!["para-1", "tbl-next", "tbl-blank"],
        "fenced ^fake-id must not appear: {blocks:?}"
    );
    for b in blocks {
        let addr = b["address"].as_str().unwrap();
        let range = b["byte_range"].as_array().unwrap();
        let start = range[0].as_u64().unwrap() as usize;
        let end = range[1].as_u64().unwrap() as usize;
        let frag = c.tool_json("read_fragment", json!({"address": addr}));
        assert_eq!(frag["kind"], "resolved", "{frag}");
        assert_eq!(frag["byte_range"], json!([start, end]));
        let frag_bytes = STANDARD
            .decode(frag["content_base64"].as_str().unwrap())
            .unwrap();
        assert_eq!(frag_bytes, &rich_bytes[start..end], "for {addr}");
    }
    let para_frag = c.tool_json("read_fragment", json!({"address": "rich#^para-1"}));
    assert_eq!(
        para_frag["text"],
        "Intro paragraph with [[notes/alpha]] link.\r\nsecond line ^para-1"
    );
    let tbl_next_frag = c.tool_json("read_fragment", json!({"address": "rich#^tbl-next"}));
    assert_eq!(
        tbl_next_frag["text"],
        "| Col A | Col B |\r\n| --- | --- |\r\n| 1 | 2 |"
    );
    let tbl_blank_frag = c.tool_json("read_fragment", json!({"address": "rich#^tbl-blank"}));
    assert_eq!(
        tbl_blank_frag["text"],
        "| X | Y |\r\n| --- | --- |\r\n| 3 | 4 |"
    );

    // Cyrillic outline and fragment round-trip
    let cyr_outline = c.tool_json("note_outline", json!({"path": "Заметки/Привет мир.md"}));
    assert_eq!(cyr_outline["revision"], sha256_rev(&cyrillic_bytes));
    let cyr_h_addr = cyr_outline["headings"][0]["address"].as_str().unwrap();
    let cyr_b_addr = cyr_outline["blocks"][0]["address"].as_str().unwrap();
    let cyr_h = c.tool_json("read_fragment", json!({"address": cyr_h_addr}));
    assert_eq!(cyr_h["path"], "Заметки/Привет мир.md");
    assert!(cyr_h["text"].as_str().unwrap().contains("# Заголовок"));
    let cyr_b = c.tool_json("read_fragment", json!({"address": cyr_b_addr}));
    assert_eq!(cyr_b["text"], "Текст с [[demo]] ссылкой ^cyr-1");

    // Relative target with `from` and [[...]] wrapper
    let rel_frag = c.tool_json(
        "read_fragment",
        json!({"address": "[[../notes/alpha#Alpha]]", "from": "dup/alpha.md"}),
    );
    assert_eq!(rel_frag["kind"], "resolved");
    assert_eq!(rel_frag["path"], "notes/alpha.md");
    assert!(rel_frag["text"].as_str().unwrap().contains("# Alpha"));

    // Ambiguous note -> same shape as resolve_link
    let amb_note = c.tool_json("read_fragment", json!({"address": "alpha#Alpha"}));
    assert_eq!(amb_note["kind"], "ambiguous");
    assert_eq!(
        amb_note["candidates"],
        json!(["dup/alpha.md", "notes/alpha.md"])
    );

    // Ambiguous duplicate heading -> ambiguous with disambiguated candidates
    let amb_heading = c.tool_json("read_fragment", json!({"address": "rich#Repeat"}));
    assert_eq!(amb_heading["kind"], "ambiguous");
    assert_eq!(amb_heading["candidates"].as_array().unwrap().len(), 2);

    // Unknown fragment -> not_found
    let bad_frag = c.tool("read_fragment", json!({"address": "rich#DoesNotExist"}));
    assert_eq!(bad_frag["isError"], true, "{bad_frag}");
    assert!(
        bad_frag["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not_found"),
        "{bad_frag}"
    );
    let bad_blk = c.tool("read_fragment", json!({"address": "rich#^no-such-block"}));
    assert_eq!(bad_blk["isError"], true, "{bad_blk}");
    assert!(
        bad_blk["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("not_found"),
        "{bad_blk}"
    );
}

#[test]
fn propose_edit_list_status_and_write_source_over_mcp() {
    let v = fixture();
    let state_tmp = tempfile::tempdir().unwrap();
    let mut c = Client::spawn_with_state(&v, state_tmp.path());

    // Read exact revision via read_source.
    let src = c.tool_json("read_source", json!({"path": "notes/alpha.md"}));
    let rev = src["revision"].as_str().unwrap().to_owned();
    let orig_bytes = fs::read(v.join("notes/alpha.md")).unwrap();

    // 1. write_source is forbidden by default (Settings -> Agents folder list is empty).
    let forbidden = c.tool(
        "write_source",
        json!({
            "path": "notes/alpha.md",
            "expected_revision": rev,
            "content_base64": STANDARD.encode(b"blocked"),
            "operation_id": "mcp-op-forbidden"
        }),
    );
    assert_eq!(forbidden["isError"], true);
    let forbidden_json: Value =
        serde_json::from_str(forbidden["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(forbidden_json["error"], "forbidden");
    assert!(forbidden_json["hint"]
        .as_str()
        .unwrap()
        .contains("propose_edit"));
    assert_eq!(fs::read(v.join("notes/alpha.md")).unwrap(), orig_bytes);

    // 2. propose_edit stores a proposal without touching the note.
    let proposed_bytes = b"---\ntitle: Alpha\ntags: [widget]\n---\n\n# Alpha\n\nProposed body.\n";
    let prop = c.tool_json(
        "propose_edit",
        json!({
            "path": "notes/alpha.md",
            "expected_revision": rev,
            "content_base64": STANDARD.encode(proposed_bytes),
            "rationale": "Refine alpha body",
            "sources": ["demo.md"],
            "operation_id": "mcp-prop-1"
        }),
    );
    let proposal_id = prop["proposal_id"].as_str().unwrap().to_owned();
    assert_eq!(prop["status"], "pending");
    assert_eq!(fs::read(v.join("notes/alpha.md")).unwrap(), orig_bytes);

    // list_proposals & proposal_status reflect the stored proposal.
    let listed = c.tool_json(
        "list_proposals",
        json!({"path": "notes/alpha.md", "status": "pending"}),
    );
    assert_eq!(listed["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(listed["proposals"][0]["proposal_id"], proposal_id);

    let status = c.tool_json("proposal_status", json!({"proposal_id": proposal_id}));
    assert_eq!(status["status"], "pending");
    assert_eq!(status["rationale"], "Refine alpha body");

    // Stale propose_edit returns conflict with current_revision.
    let stale_prop = c.tool(
        "propose_edit",
        json!({
            "path": "notes/alpha.md",
            "expected_revision": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
            "content_base64": STANDARD.encode(b"stale"),
            "rationale": "stale",
            "operation_id": "mcp-prop-stale"
        }),
    );
    assert_eq!(stale_prop["isError"], true);
    let stale_json: Value =
        serde_json::from_str(stale_prop["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(stale_json["error"], "conflict");
    assert_eq!(stale_json["current_revision"], rev);

    // 3. Enable `notes` in Settings -> Agents and test direct write_source + idempotent retry + stale conflict.
    let store =
        okilum_core::agent_write::AgentWriteStore::open(&v, Some(state_tmp.path())).unwrap();
    store.add_allowed_folder("notes").unwrap();

    let direct_bytes = b"---\ntitle: Alpha\ntags: [widget]\n---\n\n# Alpha\n\nDirect write.\n";
    let write_args = json!({
        "path": "notes/alpha.md",
        "expected_revision": rev,
        "content_base64": STANDARD.encode(direct_bytes),
        "operation_id": "mcp-write-1"
    });
    let receipt = c.tool_json("write_source", write_args.clone());
    assert_eq!(receipt["outcome"], "written");
    assert_eq!(receipt["previous_revision"], rev);
    let new_rev = receipt["revision"].as_str().unwrap().to_owned();
    assert_eq!(fs::read(v.join("notes/alpha.md")).unwrap(), direct_bytes);

    // Idempotent retry with same operation_id returns identical receipt.
    let retry_receipt = c.tool_json("write_source", write_args);
    assert_eq!(retry_receipt, receipt);

    // Stale write_source returns conflict and never overwrites.
    let stale_write = c.tool(
        "write_source",
        json!({
            "path": "notes/alpha.md",
            "expected_revision": rev,
            "content_base64": STANDARD.encode(b"overwrite attempt"),
            "operation_id": "mcp-write-stale"
        }),
    );
    assert_eq!(stale_write["isError"], true);
    let stale_write_json: Value =
        serde_json::from_str(stale_write["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(stale_write_json["error"], "conflict");
    assert_eq!(stale_write_json["conflict_id"], "mcp-write-stale");
    assert_eq!(stale_write_json["current_revision"], new_rev);
    assert_eq!(fs::read(v.join("notes/alpha.md")).unwrap(), direct_bytes);

    // Outside selected folder (`dup/alpha.md`) is still forbidden.
    let dup_src = c.tool_json("read_source", json!({"path": "dup/alpha.md"}));
    let outside = c.tool(
        "write_source",
        json!({
            "path": "dup/alpha.md",
            "expected_revision": dup_src["revision"],
            "content_base64": STANDARD.encode(b"nope"),
            "operation_id": "mcp-write-outside"
        }),
    );
    assert_eq!(outside["isError"], true);
    let outside_json: Value =
        serde_json::from_str(outside["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(outside_json["error"], "forbidden");
}
