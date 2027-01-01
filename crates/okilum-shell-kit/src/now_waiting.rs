//! State and ordering for the «Waiting for me» list in Now.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use okilum_core::now_feed::{LiveProblem, LiveQuestion};
use okilum_t3::projects::waiting::{self, Ledger, Read, Source};
use okilum_t3::{ManagerGateway, NetworkAccess};

/// The accepted Waiting state of one vault root.
#[derive(Default)]
pub struct Waiting {
    root: PathBuf,
    generation: u64,
    ledger: Ledger,
    pub gateways: BTreeMap<String, Arc<dyn ManagerGateway>>,
    confirmed: BTreeSet<(Source, String)>,
    /// The in-flight read's network permission; revoked on supersession.
    permit: Option<NetworkAccess>,
    titles: BTreeMap<PathBuf, String>,
    times: BTreeMap<u64, String>,
    /// The vault whose project discovery Now started, so render asks once.
    discovery_requested: PathBuf,
}

impl Waiting {
    /// Start a read for `root`: any older read loses its permission and its
    /// reply will be refused. A different root starts from nothing.
    pub fn begin(
        &mut self,
        root: &Path,
        titles: BTreeMap<PathBuf, String>,
    ) -> (u64, NetworkAccess) {
        if self.root != root {
            self.cancel();
            self.root = root.to_owned();
        }
        if let Some(permit) = self.permit.take() {
            permit.revoke();
        }
        self.generation = self.generation.wrapping_add(1);
        let permit = NetworkAccess::new(true);
        self.permit = Some(permit.clone());
        self.titles = titles;
        (self.generation, permit)
    }

    /// Now disabled, Agents off or another vault: stop dispatch, forget rows.
    pub fn cancel(&mut self) {
        if let Some(permit) = self.permit.take() {
            permit.revoke();
        }
        self.generation = self.generation.wrapping_add(1);
        self.ledger = Ledger::default();
        self.gateways.clear();
        self.confirmed.clear();
        self.titles.clear();
        self.times.clear();
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn request_discovery(&mut self, root: &Path) -> bool {
        if self.discovery_requested == root {
            return false;
        }
        self.discovery_requested = root.to_owned();
        true
    }

    pub fn checking(&self) -> bool {
        self.permit.is_some()
    }

    pub fn has_read_or_checking(&self) -> bool {
        !self.ledger.is_empty() || self.checking()
    }

    pub fn contains(&self, source: &Source, id: &str) -> bool {
        self.ledger.contains(source, id)
    }

    /// Accept a read only for the root and generation that dispatched it.
    pub fn accept(
        &mut self,
        root: &Path,
        generation: u64,
        reads: BTreeMap<PathBuf, Read>,
        at: u64,
        label: String,
    ) -> bool {
        if self.root != root || self.generation != generation {
            return false;
        }
        self.permit = None;
        self.ledger.apply(reads, at);
        self.confirmed
            .retain(|(source, id)| self.ledger.answer_holds(source, id));
        self.times.insert(at, label);
        let view = self.ledger.view();
        let kept: BTreeSet<_> = view
            .rows
            .iter()
            .map(|row| row.observed_at)
            .chain(view.unavailable.iter().filter_map(|item| item.observed_at))
            .chain(view.checked_at)
            .collect();
        self.times.retain(|at, _| kept.contains(at));
        true
    }

    pub fn confirm_answer(&mut self, key: (Source, String)) {
        self.confirmed.insert(key);
    }

    pub fn view(&self) -> waiting::View {
        let mut view = self.ledger.view();
        view.rows.retain(|row| {
            !self
                .confirmed
                .contains(&(row.source.clone(), row.request_id.clone()))
        });
        view
    }

    /// Stable sorts preserve each project's own question order.
    pub fn ordered_view<Rank: Ord>(&self, rank: impl Fn(&Path) -> Rank) -> waiting::View {
        let mut view = self.view();
        view.rows.sort_by_key(|row| rank(&row.source.folder));
        view.omitted.sort_by_key(|(source, _)| rank(&source.folder));
        view.unavailable
            .sort_by_key(|unavailable| rank(&unavailable.folder));
        view
    }

    pub fn time(&self, at: u64) -> String {
        self.times.get(&at).cloned().unwrap_or_else(|| "—".into())
    }

    pub fn title(&self, folder: &Path) -> String {
        self.titles.get(folder).cloned().unwrap_or_else(|| {
            folder
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        })
    }

    /// The question as T3 states it, followed by its project and freshness.
    pub fn question_lines(&self, row: &waiting::Row) -> (String, String) {
        let title = row
            .text
            .clone()
            .unwrap_or_else(|| "Question · text unavailable".to_owned());
        let project = self.title(&row.source.folder);
        let secondary = if row.stale {
            format!(
                "{project} · stale, last confirmed {}",
                self.time(row.observed_at)
            )
        } else {
            format!("{project} · {}", row.hint())
        };
        (title, secondary)
    }

    pub fn feed_live<Rank: Ord>(
        &self,
        rank: impl Fn(&Path) -> Rank,
    ) -> (Vec<LiveQuestion>, Vec<LiveProblem>) {
        let view = self.ordered_view(rank);
        let questions = view
            .rows
            .iter()
            .map(|row| {
                let project = self.title(&row.source.folder);
                LiveQuestion {
                    id: feed_id(row),
                    project: if project.is_empty() {
                        None
                    } else {
                        Some(project)
                    },
                    title: row.text.clone().unwrap_or_else(|| "Question".to_owned()),
                    detail: if row.stale {
                        format!("stale {}", self.time(row.observed_at))
                    } else if row.inline_questions().is_some() {
                        String::new()
                    } else {
                        row.hint().into()
                    },
                }
            })
            .collect();
        let problems = view
            .unavailable
            .iter()
            .map(|item| LiveProblem {
                source: self.title(&item.folder),
                detail: item.problem.clone(),
            })
            .collect();
        (questions, problems)
    }
}

pub fn feed_id(row: &waiting::Row) -> String {
    format!("{:?}", (&row.source, &row.request_id))
}
