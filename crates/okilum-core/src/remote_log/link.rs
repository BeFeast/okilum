//! Payload of `okilum://logs` links (docs/deep-links.md). The router resolves
//! the vault among roots the user already opened by the vault's portable link
//! identity (#1414, `crate::vault_link_identity`); nothing here guesses a
//! vault by name, writes an identity or touches credentials.
use super::discover::{Discover, TimeRange};
use super::Source;
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MAX_LINK_BYTES: usize = 131_072;
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteLink {
    pub version: u8,
    pub vault_id: uuid::Uuid,
    pub source_id: uuid::Uuid,
    pub state: Discover,
    // A Discover URL was matched to this endpoint. Retain it until the window
    // opens so a source edited while consent is pending cannot change it.
    #[serde(skip)]
    expected_endpoint: Option<String>,
}
impl RemoteLink {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.version == 1,
            "This remote log link needs a different Okilum version"
        );
        self.state.validate()?;
        ensure!(
            self.state.time.absolute() && self.state.refresh_paused,
            "Remote log links must carry a fixed absolute range with live paused"
        );
        Ok(())
    }
    /// The link for what a Kibana window shows now: the applied query and
    /// filters over the loaded absolute range, with live paused. `vault_id`
    /// is the vault's portable link identity (`vault_link_identity`).
    pub fn for_view(vault_id: uuid::Uuid, source: &Source, range: &TimeRange) -> Result<Self> {
        let mut state = source.discover.clone();
        state.time = range.clone();
        state.refresh_paused = true;
        let link = Self {
            version: 1,
            vault_id,
            source_id: source.id,
            state,
            expected_endpoint: None,
        };
        link.validate()?;
        Ok(link)
    }
    /// The one known root carrying this link's vault identity and holding its
    /// saved source. `known` are vault roots this computer already opened,
    /// canonical as stored. Read-only: a namesake without the identity never
    /// wins, and several roots with the same identity select nothing.
    pub fn resolve_vault(&self, known: &[PathBuf], state: &Path) -> Result<PathBuf> {
        let root = resolve_vault_id(self.vault_id, known)?;
        let sources = super::load_sources(state, &root)?;
        ensure!(
            sources.iter().any(|source| source.id == self.source_id),
            "This Kibana source is not saved in the linked vault; import it explicitly"
        );
        Ok(root)
    }

    /// Apply the link state to an in-memory copy of the selected saved source.
    pub fn source_with_state(self, sources: &[Source]) -> Result<Source> {
        self.validate()?;
        let mut source = sources
            .iter()
            .find(|source| source.id == self.source_id)
            .cloned()
            .context("This source is not saved in the selected vault; import it explicitly")?;
        ensure!(
            self.expected_endpoint
                .as_deref()
                .is_none_or(|endpoint| matches_endpoint(&source, endpoint)),
            "The saved Kibana endpoint changed; open the Discover link again"
        );
        ensure!(
            source.discover.data_view == self.state.data_view,
            "The linked data view differs from this saved source"
        );
        source.discover = self.state;
        Ok(source)
    }

    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(self)?);
        let value = format!("okilum://logs?v=1&payload={payload}");
        ensure!(
            value.len() <= MAX_LINK_BYTES,
            "Remote log link exceeds 128 KiB"
        );
        Ok(value)
    }
}

fn resolve_vault_id(vault_id: uuid::Uuid, known: &[PathBuf]) -> Result<PathBuf> {
    let wanted = vault_id.to_string();
    let mut roots: Vec<&PathBuf> = Vec::new();
    for root in known {
        let here = crate::vault_link_identity::read(root).ok().flatten();
        if here.as_deref() == Some(wanted.as_str()) && !roots.contains(&root) {
            roots.push(root);
        }
    }
    let root = match roots.as_slice() {
            [root] => *root,
            [] => anyhow::bail!(
                "This log link belongs to a vault that is not open in Okilum on this computer"
            ),
            _ => anyhow::bail!(
                "Several vaults on this computer have this log link\u{2019}s identity, so no vault was opened"
            ),
        };
    Ok(root.clone())
}

fn matches_endpoint(source: &Source, endpoint: &str) -> bool {
    url::Url::parse(&source.endpoint)
        .is_ok_and(|url| url.as_str().trim_end_matches('/') == endpoint)
}

#[derive(Debug, PartialEq)]
pub enum IncomingLink {
    Saved(RemoteLink),
    Discover {
        vault_id: uuid::Uuid,
        endpoint: String,
        state: Discover,
    },
}

impl IncomingLink {
    /// Resolve a source using only the known vault identities and local saved
    /// sources. Discover's relative times share one instant and live is paused.
    pub fn resolve(
        self,
        known: &[PathBuf],
        local_state: &Path,
        now: time::OffsetDateTime,
    ) -> Result<(PathBuf, RemoteLink)> {
        let (vault_id, endpoint, mut state) = match self {
            Self::Saved(link) => return Ok((link.resolve_vault(known, local_state)?, link)),
            Self::Discover {
                vault_id,
                endpoint,
                state,
            } => (vault_id, endpoint, state),
        };
        let root = resolve_vault_id(vault_id, known)?;
        let sources = super::load_sources(local_state, &root)?;
        let mut matches = sources.iter().filter(|source| {
            source.discover.data_view == state.data_view && matches_endpoint(source, &endpoint)
        });
        let source = matches.next().context(
            "No saved Kibana source matches. Please import it explicitly in the linked vault.",
        )?;
        ensure!(
            matches.next().is_none(),
            "Several saved Kibana sources match this Discover link"
        );
        state.time = state.time.resolve(now)?;
        state.refresh_paused = true;
        let link = RemoteLink {
            version: 1,
            vault_id,
            source_id: source.id,
            state,
            expected_endpoint: Some(endpoint),
        };
        Ok((root, link))
    }

    /// `Some(Err)` claims a malformed logs route so the router must refuse it,
    /// never fall through to note/file or name-based vault resolution.
    pub fn parse(input: &str) -> Option<Result<Self>> {
        // Bound work before URL parsing or case conversion. This deliberately
        // only inspects the route prefix, even for an untrusted enormous URL.
        let claims_logs = input
            .get(..13)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("okilum://logs"))
            && input.as_bytes().get(13).is_none_or(|b| {
                matches!(
                    b,
                    b'/' | b'?' | b'#' | b':' | b'\\' | b'%' | b' ' | b'\t' | b'\r' | b'\n'
                )
            });
        if input.len() > MAX_LINK_BYTES {
            return claims_logs.then(|| Err(anyhow::anyhow!("Remote log link exceeds 128 KiB")));
        }
        let url = match url::Url::parse(input) {
            Ok(url) => url,
            Err(_) => {
                return claims_logs.then(|| Err(anyhow::anyhow!("Malformed remote log link")))
            }
        };
        if url.scheme() != "okilum"
            || !url
                .host_str()
                .is_some_and(|host| host.eq_ignore_ascii_case("logs"))
        {
            return None;
        }
        Some((|| {
            ensure!(
                url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none()
                    && url.fragment().is_none()
                    && matches!(url.path(), "" | "/"),
                "Malformed remote log link"
            );
            let mut version = None;
            let mut payload = None;
            let mut vault = None;
            let mut discover = None;
            for (key, value) in url.query_pairs() {
                match key.as_ref() {
                    "v" => {
                        ensure!(version.is_none(), "Duplicate remote link version");
                        version = Some(value.into_owned());
                    }
                    "payload" => {
                        ensure!(payload.is_none(), "Duplicate remote link payload");
                        payload = Some(value.into_owned());
                    }
                    "vault" => {
                        ensure!(vault.is_none(), "Duplicate remote link vault");
                        vault = Some(value);
                    }
                    "discover" => {
                        ensure!(discover.is_none(), "Duplicate remote link Discover URL");
                        discover = Some(value);
                    }
                    _ => anyhow::bail!("Unsupported remote link parameter"),
                }
            }
            ensure!(
                version.as_deref() == Some("1"),
                "Unsupported remote log link version"
            );
            if let Some(payload) = payload {
                ensure!(
                    vault.is_none() && discover.is_none(),
                    "A remote log link must use either payload or vault and discover"
                );
                let bytes = URL_SAFE_NO_PAD
                    .decode(payload)
                    .context("Malformed remote log payload")?;
                let link: RemoteLink =
                    serde_json::from_slice(&bytes).context("Unsupported remote log payload")?;
                link.validate()?;
                return Ok(Self::Saved(link));
            }
            let vault_id = uuid::Uuid::parse_str(&vault.context("Remote log vault is missing")?)
                .context("Invalid remote log vault id")?;
            let (endpoint, state) =
                super::discover::import(&discover.context("Remote log Discover URL is missing")?)?;
            Ok(Self::Discover {
                vault_id,
                endpoint,
                state,
            })
        })())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn same_query_filters_unicode_and_absolute_nanos_round_trip_without_endpoint_or_key() {
        let link = RemoteLink {
            version: 1,
            vault_id: uuid::Uuid::new_v4(),
            source_id: uuid::Uuid::new_v4(),
            state: super::super::tests::state(),
            expected_endpoint: None,
        };
        let encoded = link.encode().unwrap();
        assert!(encoded.starts_with("okilum://logs?"));
        assert_eq!(
            IncomingLink::parse(&encoded).unwrap().unwrap(),
            IncomingLink::Saved(link.clone())
        );
        assert_eq!(
            IncomingLink::parse(&encoded.replacen("//logs", "//LOGS", 1))
                .unwrap()
                .unwrap(),
            IncomingLink::Saved(link.clone())
        );
        assert!(IncomingLink::parse("okilum://LoGs?v=2").unwrap().is_err());
        assert!(IncomingLink::parse("okilum://LoGs?payload=invalid")
            .unwrap()
            .is_err());
        for prefix in ["okilum://LOGS?payload=", "okilum://logs:invalid/"] {
            let oversized = format!("{prefix}{}", "x".repeat(MAX_LINK_BYTES));
            assert!(IncomingLink::parse(&oversized)
                .unwrap()
                .unwrap_err()
                .to_string()
                .contains("128 KiB"));
        }
        assert!(IncomingLink::parse(&format!(
            "okilum://file?path={}",
            "x".repeat(MAX_LINK_BYTES)
        ))
        .is_none());
        assert!(!encoded.contains("https"));
        assert!(IncomingLink::parse(&(encoded + "&payload=x"))
            .unwrap()
            .is_err());
        assert!(IncomingLink::parse("okilum://logs?v=2").unwrap().is_err());
        assert!(IncomingLink::parse("okilum://file?path=a").is_none());
        let mut relative = link;
        relative.state.time.to = "now".into();
        assert!(relative.encode().is_err());
    }

    const DISCOVER_URL: &str = concat!(
        "https://LOGS.example:443/s/work/app/discover#/?",
        "_a=(index:events,query:(language:kuery,query:'service%3A%22A%2BB%22'),",
        "columns:!(details),sort:!(!('@timestamp',desc)))",
        "&_g=(time:(from:now-15m,to:now),refreshInterval:(pause:!f,value:5000))"
    );

    fn discover_link(vault: &str, discover: &str) -> String {
        let mut url = url::Url::parse("okilum://logs?v=1").unwrap();
        url.query_pairs_mut()
            .append_pair("vault", vault)
            .append_pair("discover", discover);
        url.into()
    }

    #[test]
    fn discover_link_rejects_invalid_or_ambiguous_input() {
        let vault = uuid::Uuid::new_v4().to_string();
        let link = discover_link(&vault, DISCOVER_URL);
        for invalid in [
            format!("{link}&vault={vault}"),
            format!("{link}&discover=other"),
            format!("{link}&payload=other"),
            format!("{link}&v=1"),
            format!("okilum://logs?v=1&vault={vault}"),
            "okilum://logs?v=1&discover=https%3A%2F%2Flogs.example".into(),
            discover_link("invalid", DISCOVER_URL),
            discover_link(&vault, &DISCOVER_URL.replace("https:", "http:")),
            discover_link(&vault, &DISCOVER_URL.replace("LOGS", "user:secret@LOGS")),
            discover_link(&vault, &DISCOVER_URL.replace("kuery", "lucene")),
        ] {
            assert!(IncomingLink::parse(&invalid).unwrap().is_err(), "{invalid}");
        }
    }

    #[test]
    fn discover_link_matches_one_source_in_its_vault_and_freezes_time() {
        use super::super::{load_sources, save_source};
        use crate::vault_link_identity::for_copy;
        let local = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let id = for_copy(vault.path()).unwrap();
        let other_id = for_copy(other.path()).unwrap();
        let source = Source::direct("Work", "https://logs.example/s/work/", "events", "").unwrap();
        save_source(local.path(), vault.path(), &source).unwrap();
        save_source(local.path(), other.path(), &source).unwrap();
        let known = [other.path().to_owned(), vault.path().to_owned()];
        let now = time::OffsetDateTime::UNIX_EPOCH;
        let resolve = |id: &str, discover: &str| {
            IncomingLink::parse(&discover_link(id, discover))
                .unwrap()
                .unwrap()
                .resolve(&known, local.path(), now)
        };

        let (root, link) = resolve(&id, DISCOVER_URL).unwrap();
        assert_eq!(root, vault.path());
        assert_eq!(link.source_id, source.id);
        assert_eq!(link.state.query.query, "service:\"A+B\"");
        assert_eq!(link.state.columns, ["details"]);
        assert!(link.state.refresh_paused);
        assert_eq!(
            link.state.time,
            TimeRange {
                from: "1969-12-31T23:45:00Z".into(),
                to: "1970-01-01T00:00:00Z".into(),
            }
        );
        let selected = link
            .clone()
            .source_with_state(std::slice::from_ref(&source))
            .unwrap();
        assert_eq!(selected.discover, link.state);
        let mut edited = source.clone();
        edited.endpoint = "https://logs.example/s/other".into();
        assert!(link.source_with_state(&[edited]).is_err());

        for discover in [
            DISCOVER_URL.replace("/s/work/", "/s/other/"),
            DISCOVER_URL.replace("index:events", "index:metrics"),
        ] {
            let err = resolve(&id, &discover).unwrap_err();
            assert!(err.to_string().contains("import it explicitly"), "{err}");
        }
        assert_eq!(resolve(&other_id, DISCOVER_URL).unwrap().0, other.path());
        assert!(resolve(&uuid::Uuid::new_v4().to_string(), DISCOVER_URL).is_err());
        assert_eq!(
            load_sources(local.path(), vault.path()).unwrap(),
            std::slice::from_ref(&source)
        );

        let duplicate = Source {
            id: uuid::Uuid::new_v4(),
            ..source
        };
        save_source(local.path(), vault.path(), &duplicate).unwrap();
        let err = resolve(&id, DISCOVER_URL).unwrap_err();
        assert!(
            err.to_string().contains("Several saved Kibana sources"),
            "{err}"
        );
    }

    fn source() -> Source {
        let mut source = Source::direct("Synthetic", "https://logs.example", "events", "").unwrap();
        source.discover = super::super::tests::state();
        source
    }

    #[test]
    fn view_link_freezes_the_loaded_range_and_pauses_live() {
        let vault = uuid::Uuid::new_v4();
        let mut source = source();
        source.discover.time = TimeRange {
            from: "now-15m".into(),
            to: "now".into(),
        };
        source.discover.refresh_paused = false;
        let loaded = TimeRange {
            from: "2026-11-13T10:00:00Z".into(),
            to: "2026-11-13T10:15:00Z".into(),
        };
        let link = RemoteLink::for_view(vault, &source, &loaded).unwrap();
        assert_eq!(link.state.time, loaded);
        assert!(link.state.refresh_paused);
        assert_eq!(link.state.filters, source.discover.filters);
        assert_eq!(link.source_id, source.id);
        assert_eq!(link.vault_id, vault);
        let decoded = IncomingLink::parse(&link.encode().unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(decoded, IncomingLink::Saved(link));
        // Control: a relative range is refused, never silently linked.
        assert!(RemoteLink::for_view(vault, &source, &source.discover.time).is_err());
    }

    #[test]
    fn link_resolves_only_the_vault_that_saved_its_source() {
        use crate::vault_link_identity::{for_copy, read, FILE};
        let state = tempfile::tempdir().unwrap();
        let roots = tempfile::tempdir().unwrap();
        let work = roots.path().join("work");
        // Same folder name elsewhere: a name match must never win.
        let other = roots.path().join("elsewhere").join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let source = source();
        super::super::save_source(state.path(), &work, &source).unwrap();
        let range = TimeRange {
            from: "2026-11-13T10:00:00Z".into(),
            to: "2026-11-13T10:15:00Z".into(),
        };
        let id = uuid::Uuid::parse_str(&for_copy(&work).unwrap()).unwrap();
        let link = RemoteLink::for_view(id, &source, &range).unwrap();
        let known = vec![other.clone(), work.clone()];
        assert_eq!(link.resolve_vault(&known, state.path()).unwrap(), work);
        // Resolution is read-only: the namesake gains no identity.
        assert_eq!(read(&other).unwrap(), None);
        assert!(!other.join(".okilum").exists());
        let missing = link
            .resolve_vault(std::slice::from_ref(&other), state.path())
            .unwrap_err();
        assert!(
            missing.to_string().contains("not open in Okilum"),
            "{missing}"
        );
        // The vault is known but the source was never saved there.
        let mut foreign = link.clone();
        foreign.source_id = uuid::Uuid::new_v4();
        let unsaved = foreign.resolve_vault(&known, state.path()).unwrap_err();
        assert!(unsaved.to_string().contains("not saved"), "{unsaved}");
        // A namesake with its own, different identity still never wins.
        let other_id = for_copy(&other).unwrap();
        assert_ne!(other_id, id.to_string());
        assert_eq!(link.resolve_vault(&known, state.path()).unwrap(), work);
        // Two roots with the same identity (a copied vault): select nothing.
        std::fs::write(other.join(FILE), std::fs::read(work.join(FILE)).unwrap()).unwrap();
        let ambiguous = link.resolve_vault(&known, state.path()).unwrap_err();
        assert!(
            ambiguous.to_string().contains("Several vaults"),
            "{ambiguous}"
        );
    }
}
