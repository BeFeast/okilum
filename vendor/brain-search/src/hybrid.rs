use super::*;
use serde_json::json;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use tantivy::{collector::DocSetCollector, query::TermSetQuery};

const DEPTH: usize = 40;
const SEMANTIC_FLOOR: f32 = 0.81;
const SEMANTIC_MARGIN: f32 = 0.018;
const CORROBORATION_WEIGHT: f32 = 0.45;
const SOCKET_TIMEOUT: Duration = Duration::from_millis(250);
const MAX_REPLY_BYTES: u64 = 256 * 1024;

fn vault_id(vault: &Path) -> io::Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(fs::canonicalize(vault)?.as_os_str().as_encoded_bytes())
    ))
}

pub fn export_embedding_notes(vault: &Path, mut out: impl Write) -> Result<(), SearchError> {
    let id = vault_id(vault)?;
    writeln!(out, "{}", json!({"vault": id}))?;
    for path in scan_vault(vault)?.keys() {
        let bytes = fs::read(vault.join(path))?;
        let note = parse_markdown(path, &String::from_utf8_lossy(&bytes));
        writeln!(
            out,
            "{}",
            json!({
                "path": path, "fingerprint": format!("{:x}", Sha256::digest(&bytes)),
                "title": note.title, "body": note.body, "tags": note.tags,
                "layer": note.layer, "area": note.area,
            })
        )?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Candidate {
    path: String,
    fingerprint: String,
    cosine: f32,
}

#[derive(Deserialize)]
struct Reply {
    hits: Option<Vec<Candidate>>,
    error: Option<String>,
}

fn semantic_candidates(
    vault: &Path,
    socket: &Path,
    query: &str,
    layer: &str,
    area: &str,
) -> Result<Vec<Candidate>, SearchError> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    stream.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    writeln!(
        stream,
        "{}",
        json!({
            "vault": vault_id(vault)?, "query": query, "layer": layer, "area": area, "limit": DEPTH,
        })
    )?;
    let mut line = Vec::new();
    BufReader::new(stream)
        .take(MAX_REPLY_BYTES)
        .read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Err(SearchError::Invalid(
            "invalid hybrid response framing".into(),
        ));
    }
    let reply: Reply = serde_json::from_slice(&line)?;
    let hits = reply.hits.ok_or_else(|| {
        SearchError::Invalid(format!(
            "hybrid search unavailable: {}",
            reply.error.as_deref().unwrap_or("missing candidates")
        ))
    })?;
    if hits.len() > DEPTH {
        return Err(SearchError::Invalid("too many hybrid candidates".into()));
    }
    Ok(hits)
}

impl SearchIndex {
    /// Fuse accepted lexical results with validated local semantic candidates.
    pub fn search_hybrid(
        &self,
        vault: &Path,
        socket: &Path,
        query: &str,
        options: &SearchOptions,
    ) -> Result<SearchResponse, SearchError> {
        if options.min_score.is_some() || query.chars().count() > 2048 {
            return Err(SearchError::Invalid(
                "hybrid search requires default lexical evidence and at most 2048 query characters"
                    .into(),
            ));
        }
        let mut response = self.search(
            query,
            &SearchOptions {
                limit: options.limit.max(DEPTH),
                ..options.clone()
            },
        )?;
        if options.limit == 0 || query.trim().is_empty() || response.total_docs == 0 {
            response.hits.clear();
            response.abstained = true;
            return Ok(response);
        }
        let layer = options
            .layer
            .as_deref()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let area = normalize_area(options.area.as_deref().unwrap_or_default());
        let candidates = semantic_candidates(vault, socket, query.trim(), &layer, &area)?;
        let searcher = self.reader.searcher();
        let mut verified = BTreeMap::new();
        if !candidates.is_empty() {
            let lookup = TermSetQuery::new(
                candidates
                    .iter()
                    .map(|hit| Term::from_field_text(self.fields.path, &hit.path)),
            );
            for address in searcher.search(&lookup, &DocSetCollector)? {
                let doc: TantivyDocument = searcher.doc(address)?;
                let hit = self.to_hit(&doc, 0.0);
                if (layer.is_empty() || hit.layer == layer) && (area.is_empty() || hit.area == area)
                {
                    let fingerprint = doc
                        .get_first(self.fields.fingerprint)
                        .and_then(|value| value.as_str())
                        .unwrap_or_default()
                        .to_owned();
                    verified.insert(hit.path.clone(), (hit, fingerprint));
                }
            }
        }

        let mut fused = BTreeMap::new();
        for (rank, mut hit) in response.hits.drain(..).enumerate() {
            hit.score = 1.0 / (20 + rank) as f32;
            fused.insert(hit.path.clone(), hit);
        }
        let mut semantic_hits = Vec::new();
        for candidate in candidates {
            let Some((hit, fingerprint)) = verified.remove(&candidate.path) else {
                continue;
            };
            if fingerprint != candidate.fingerprint || !(-1.0..=1.0).contains(&candidate.cosine) {
                continue;
            }
            semantic_hits.push((hit, candidate.cosine));
        }
        semantic_hits.sort_by(|left, right| right.1.total_cmp(&left.1));
        response.semantic_score = semantic_hits.first().map(|(_, cosine)| *cosine);
        let standout = semantic_hits.first().is_some_and(|(_, cosine)| {
            *cosine >= SEMANTIC_FLOOR
                && semantic_hits
                    .get(1)
                    .is_none_or(|(_, next)| cosine - next >= SEMANTIC_MARGIN)
        });
        for (rank, (hit, cosine)) in semantic_hits.into_iter().enumerate() {
            if cosine < SEMANTIC_FLOOR {
                break;
            }
            if let Some(lexical) = fused.get_mut(&hit.path) {
                lexical.score += CORROBORATION_WEIGHT / (20 + rank) as f32;
            } else if rank == 0 && standout {
                fused.insert(
                    hit.path.clone(),
                    SearchHit {
                        score: 0.85 / 20.0,
                        ..hit
                    },
                );
            }
        }
        response.hits = fused.into_values().collect();
        response
            .hits
            .sort_by(|left, right| right.score.total_cmp(&left.score));
        response.hits.truncate(options.limit);
        response.abstained = response.hits.is_empty();
        Ok(response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use tempfile::TempDir;

    #[test]
    fn hybrid_accepts_only_current_scoped_candidates() {
        let vault = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(vault.path().join("knowledge")).unwrap();
        fs::create_dir(vault.path().join("inbox")).unwrap();
        let note = b"# Greenhouse\nA guide to growing tomatoes in winter.\n";
        fs::write(vault.path().join("knowledge/current.md"), note).unwrap();
        fs::write(vault.path().join("knowledge/stale.md"), note).unwrap();
        fs::write(vault.path().join("inbox/wrong-layer.md"), note).unwrap();
        let index = SearchIndex::open(state.path()).unwrap();
        index.sync(vault.path()).unwrap();
        let socket = state.path().join("vectors.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let id = vault_id(vault.path()).unwrap();
        let worker =
            thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut line = String::new();
                BufReader::new(&mut stream).read_line(&mut line).unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                assert_eq!(request["vault"], id);
                assert_eq!(request["layer"], "knowledge");
                let fingerprint = format!("{:x}", Sha256::digest(note));
                writeln!(stream, "{}", json!({"hits": [
                {"path": "knowledge/stale.md", "fingerprint": "outdated", "cosine": 0.99},
                {"path": "inbox/wrong-layer.md", "fingerprint": fingerprint, "cosine": 0.98},
                {"path": "knowledge/deleted.md", "fingerprint": fingerprint, "cosine": 0.97},
                {"path": "knowledge/current.md", "fingerprint": fingerprint, "cosine": 0.92},
            ]})).unwrap();
            });
        let options = SearchOptions {
            layer: Some("Knowledge".into()),
            ..Default::default()
        };
        let query = "выращивание помидоров зимой";
        assert!(index.search(query, &options).unwrap().abstained);
        let response = index
            .search_hybrid(vault.path(), &socket, query, &options)
            .unwrap();
        worker.join().unwrap();
        assert_eq!(response.hits.len(), 1);
        assert_eq!(response.hits[0].path, "knowledge/current.md");
        assert_eq!(response.semantic_score, Some(0.92));
        assert!(index
            .search_hybrid(vault.path(), &socket, query, &options)
            .is_err());
    }

    #[test]
    fn hybrid_abstains_on_ambiguous_dense_only_candidates() {
        let vault = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let note = b"# Greenhouse\nA winter growing guide.\n";
        fs::write(vault.path().join("one.md"), note).unwrap();
        fs::write(vault.path().join("two.md"), note).unwrap();
        let index = SearchIndex::open(state.path()).unwrap();
        index.sync(vault.path()).unwrap();
        let socket = state.path().join("vectors.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            BufReader::new(&mut stream)
                .read_line(&mut String::new())
                .unwrap();
            let fingerprint = format!("{:x}", Sha256::digest(note));
            writeln!(
                stream,
                "{}",
                json!({"hits": [
                    {"path": "one.md", "fingerprint": fingerprint, "cosine": 0.86},
                    {"path": "two.md", "fingerprint": fingerprint, "cosine": 0.85},
                ]})
            )
            .unwrap();
        });
        let result = index
            .search_hybrid(
                vault.path(),
                &socket,
                "зимнее садоводство",
                &SearchOptions::default(),
            )
            .unwrap();
        worker.join().unwrap();
        assert!(result.abstained);
        assert_eq!(result.semantic_score, Some(0.86));
    }
}
