use super::*;

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 12, 17).unwrap()
}

fn vault() -> tempfile::TempDir {
    let vault = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(vault.path().join(FOLDER)).unwrap();
    vault
}

fn ready(root: &Path) -> Vec<Idea> {
    match load(root) {
        Outcome::Ready(ideas) => ideas,
        Outcome::Absent => panic!("ideas folder must load"),
    }
}

fn write(root: &Path, name: &str, source: &str) {
    std::fs::write(root.join(FOLDER).join(name), source).unwrap();
}

const AIRPLAY: &str = "---\ntype: idea\narea: Dev\nstatus: active\nstatus_legacy: captured\n\
idea_id: 66f5fd42-4c78-4039-b18b-526ca2aaadc1\npromotion_ready: false\npromoted_to: null\n\
created: 2026-11-27\nupdated: 2026-12-16\ntags: [dev, intake, ideation]\n---\n\n\
# AirPlay replacement\n\nBody.\n";

#[test]
fn status_legacy_wins_over_status_and_promoted_to_wins_over_both() {
    assert_eq!(
        classify(Some("active"), Some("exploring"), None, false),
        Stage::InWork(Step::Exploring)
    );
    assert_eq!(
        classify(Some("prototyping"), None, None, false),
        Stage::InWork(Step::Prototyping)
    );
    assert_eq!(
        classify(Some("active"), Some("captured"), None, false),
        Stage::Captured
    );
    assert_eq!(
        classify(Some("active"), Some("idea"), None, false),
        Stage::Captured
    );
    // The live Grove schema: current `parked`, legacy `proposed`.
    assert_eq!(
        classify(Some("parked"), Some("proposed"), None, false),
        Stage::Parked
    );
    assert_eq!(
        classify(Some("rejected"), None, None, false),
        Stage::Rejected
    );
    assert_eq!(
        classify(Some("active"), Some("captured"), None, true),
        Stage::InWork(Step::PromotionReady)
    );
    assert_eq!(
        classify(Some("promoted"), None, None, false),
        Stage::Promoted
    );
    let link = Link::Note("state/dev/okilum/@index.md".into());
    assert_eq!(
        classify(Some("active"), Some("captured"), Some(&link), false),
        Stage::Promoted
    );
    assert_eq!(Stage::Captured.label(), "идея");
    assert_eq!(Stage::InWork(Step::Exploring).label(), "в работе");
    assert_eq!(Stage::Promoted.label(), "в проекте");
}

#[test]
fn promoted_to_links_resolve_to_notes_or_urls() {
    assert_eq!(
        parse_link("[[state/dev/okilum/@index]]"),
        Some(Link::Note("state/dev/okilum/@index.md".into()))
    );
    assert_eq!(
        parse_link("[[state/dev/okilum/@index|Okilum]]"),
        Some(Link::Note("state/dev/okilum/@index.md".into()))
    );
    assert_eq!(
        parse_link("[Okilum](state/dev/okilum/@index.md)"),
        Some(Link::Note("state/dev/okilum/@index.md".into()))
    );
    assert_eq!(
        parse_link("https://git.example/okilum"),
        Some(Link::Url("https://git.example/okilum".into()))
    );
    assert_eq!(parse_link("null"), None);
    assert_eq!(parse_link(""), None);
    assert_eq!(parse_link("[[../escape]]"), None);
    assert_eq!(
        Link::Note("state/dev/okilum/@index.md".into()).label(),
        "okilum"
    );
    assert_eq!(Link::Note("state/dev/x/plan.md".into()).label(), "plan");
    assert_eq!(
        Link::Url("https://git.example/okilum/".into()).label(),
        "git.example/okilum"
    );
}

#[test]
fn reads_existing_idea_and_ignores_index_base_and_reviews() {
    let vault = vault();
    write(vault.path(), "airplay-replacement.md", AIRPLAY);
    write(
        vault.path(),
        "@index.md",
        "---\ntitle: Dev Idea Inventory\ntype: meta\n---\n# Index\n",
    );
    write(vault.path(), "ideas.base", "views: []\n");
    write(
        vault.path(),
        "Limenora-PRD-review.md",
        "---\ntitle: Review\ntype: note\nstatus: active\n---\nText\n",
    );
    write(vault.path(), "no-frontmatter.md", "# Plain\n");
    let ideas = ready(vault.path());
    assert_eq!(ideas.len(), 1, "{ideas:?}");
    let idea = &ideas[0];
    assert_eq!(idea.id, "66f5fd42-4c78-4039-b18b-526ca2aaadc1");
    assert_eq!(idea.title, "AirPlay replacement");
    assert_eq!(idea.path, "state/dev/intake/ideas/airplay-replacement.md");
    assert_eq!(idea.stage, Stage::Captured);
    assert_eq!(idea.updated, NaiveDate::from_ymd_opt(2026, 12, 16));
    assert_eq!(idea.origin, Origin::Note);
}

#[test]
fn missing_folder_hides_the_card() {
    let vault = tempfile::tempdir().unwrap();
    assert_eq!(load(vault.path()), Outcome::Absent);
}

#[test]
fn capture_raw_text_writes_the_grove_contract_and_reloads() {
    let vault = vault();
    let path = capture(
        vault.path(),
        "Голосовые заметки прямо в Пульт\nчтобы не терять мысли",
        day(),
    )
    .unwrap();
    assert_eq!(
        path,
        "state/dev/intake/ideas/2026-12-17-golosovye-zametki-pryamo-v-pult.md"
    );
    let source = std::fs::read_to_string(vault.path().join(&path)).unwrap();
    let (yaml, body) = crate::render::split_frontmatter(&source).unwrap();
    let map: serde_yaml::Mapping = serde_yaml::from_str(yaml).unwrap();
    for (key, value) in [
        ("type", "idea"),
        ("area", "Dev"),
        ("context", "intake"),
        ("status", "active"),
        ("status_legacy", "captured"),
        ("layer", "state"),
        ("created", "2026-12-17"),
        ("updated", "2026-12-17"),
    ] {
        assert_eq!(map[key].as_str(), Some(value), "{key}");
    }
    for key in ["waiting_on", "resume_when", "promoted_to"] {
        assert!(map[key].is_null(), "{key}");
    }
    assert_eq!(map["promotion_ready"].as_bool(), Some(false));
    assert_eq!(map["tags"].as_sequence().unwrap().len(), 3);
    let id = map["idea_id"].as_str().unwrap();
    assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 4);
    assert_eq!(
        body.trim_start(),
        "# Голосовые заметки прямо в Пульт\n\nГолосовые заметки прямо в Пульт\nчтобы не терять мысли\n"
    );
    // A restart re-reads the same idea from disk.
    let ideas = ready(vault.path());
    assert_eq!(ideas.len(), 1);
    assert_eq!(ideas[0].id, id);
    assert_eq!(ideas[0].stage, Stage::Captured);
    assert_eq!(ideas[0].title, "Голосовые заметки прямо в Пульт");
}

#[test]
fn capture_url_only_uses_host_and_path_as_title() {
    let vault = vault();
    let url = "https://github.com/zed-industries/zed/pull/123";
    let path = capture(vault.path(), url, day()).unwrap();
    assert_eq!(
        path,
        "state/dev/intake/ideas/2026-12-17-github-com-zed-industries-zed-pull-123.md"
    );
    let source = std::fs::read_to_string(vault.path().join(&path)).unwrap();
    assert!(source.ends_with(&format!(
        "# github.com/zed-industries/zed/pull/123\n\n{url}\n"
    )));
}

#[test]
fn duplicate_titles_never_overwrite_or_reuse_an_id() {
    let vault = vault();
    let taken = format!("{FOLDER}/2026-12-17-same-idea.md");
    std::fs::write(vault.path().join(&taken), "keep me").unwrap();
    let second = capture(vault.path(), "Same idea", day()).unwrap();
    let third = capture(vault.path(), "Same idea", day()).unwrap();
    assert_eq!(second, format!("{FOLDER}/2026-12-17-same-idea-2.md"));
    assert_eq!(third, format!("{FOLDER}/2026-12-17-same-idea-3.md"));
    assert_eq!(
        std::fs::read_to_string(vault.path().join(&taken)).unwrap(),
        "keep me"
    );
    let ids: BTreeSet<_> = ready(vault.path()).into_iter().map(|i| i.id).collect();
    assert_eq!(ids.len(), 2);
}

#[test]
fn capture_rejects_blank_text_and_missing_folder() {
    let vault = vault();
    assert!(capture(vault.path(), "  \n ", day()).is_err());
    let empty = tempfile::tempdir().unwrap();
    assert!(capture(empty.path(), "idea", day()).is_err());
    assert!(!empty.path().join("state").exists());
}

#[test]
fn slugs_are_ascii_windows_safe_and_bounded() {
    assert_eq!(slug("Пульт Grove: идеи"), "pult-grove-idei");
    assert_eq!(slug("Café — déjà vu"), "cafe-deja-vu");
    assert_eq!(slug("a<b>c:d\"e/f\\g|h?i*j"), "a-b-c-d-e-f-g-h-i-j");
    assert_eq!(slug("con"), "con");
    assert_eq!(slug("😀 !!"), "idea");
    let long = slug(&"слово ".repeat(40));
    assert!(long.len() <= MAX_SLUG, "{long}");
    assert!(!long.ends_with('-'));
    for text in ["Пульт Grove: идеи", "x".repeat(200).as_str(), "..."] {
        let name = format!("2026-12-17-{}.md", slug(text));
        assert!(name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.'));
    }
}

#[test]
fn titles_come_from_the_first_line() {
    assert_eq!(derive_title("\n\n  # Heading  \nmore"), "Heading");
    assert_eq!(derive_title("https://www.example.com/a/"), "example.com/a");
    let long = derive_title(&"я".repeat(200));
    assert_eq!(long.chars().count(), MAX_TITLE + 1);
    assert!(long.ends_with('…'));
}

fn ranked(id: &str, path: &str, status: &str) -> crate::ideas_ranked::Idea {
    serde_json::from_value(ranked_json(id, path, status)).unwrap()
}

fn ranked_json(id: &str, path: &str, status: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "title": format!("ranked {id}"),
        "source_path": path,
        "area": "AI",
        "score": 1.0,
        "score_parts": {"fit": 0.0, "market": 0.0, "effort": 0.0, "recurrence": 0.0},
        "evidence": [],
        "status": status,
        "proposed_actions": [],
    })
}

#[test]
fn live_notes_and_nightly_snapshot_merge_once_per_idea_id() {
    let note = parse_note(&format!("{FOLDER}/airplay-replacement.md"), AIRPLAY).unwrap();
    let merged = merge(
        vec![note],
        &[
            // Same idea, stale snapshot status: the live note wins.
            ranked(
                "66f5fd42-4c78-4039-b18b-526ca2aaadc1",
                "state/dev/intake/ideas/airplay-replacement.md",
                "parked",
            ),
            // From another source: kept, never dropped or copied twice.
            ranked("implication-x-0", "state/ai/intake/ideas/x.md", "parked"),
        ],
    );
    assert_eq!(merged.len(), 2, "{merged:?}");
    assert_eq!(merged[0].id, "66f5fd42-4c78-4039-b18b-526ca2aaadc1");
    assert_eq!(merged[0].stage, Stage::Captured);
    assert_eq!(merged[0].origin, Origin::Note);
    assert_eq!(merged[1].id, "implication-x-0");
    assert_eq!(merged[1].origin, Origin::Ranked);
    assert_eq!(merged[1].path, "state/ai/intake/ideas/x.md");
}

#[test]
fn load_reads_the_snapshot_without_duplicating_a_fresh_capture() {
    let vault = vault();
    let path = capture(vault.path(), "Fresh idea", day()).unwrap();
    let id = ready(vault.path())[0].id.clone();
    let out = vault.path().join("@views/out");
    std::fs::create_dir_all(&out).unwrap();
    let snapshot = serde_json::json!({
        "version": 1,
        "generated_at": "2026-12-18T03:00:00Z",
        "items": [
            ranked_json(&id, &path, "parked"),
            ranked_json("other", "state/ai/intake/ideas/o.md", "parked"),
        ],
    });
    std::fs::write(out.join("ideas-ranked.json"), snapshot.to_string()).unwrap();
    let snapshot_before = std::fs::read(out.join("ideas-ranked.json")).unwrap();
    let ideas = ready(vault.path());
    let ids: Vec<_> = ideas.iter().map(|idea| idea.id.as_str()).collect();
    assert_eq!(ids, [id.as_str(), "other"]);
    assert_eq!(ideas[0].title, "Fresh idea");
    // Reading never writes the nightly output.
    assert_eq!(
        std::fs::read(out.join("ideas-ranked.json")).unwrap(),
        snapshot_before
    );
}

#[test]
fn sort_puts_raw_and_in_work_first_newest_first_then_outcomes_then_parked() {
    let at = |d| NaiveDate::from_ymd_opt(2026, 12, d);
    let idea = |id: &str, stage, updated| Idea {
        id: id.into(),
        title: id.into(),
        path: format!("{FOLDER}/{id}.md"),
        stage,
        promoted_to: None,
        created: None,
        updated,
        origin: Origin::Note,
    };
    let merged = merge(
        vec![
            idea("parked", Stage::Parked, at(17)),
            idea("promoted", Stage::Promoted, at(16)),
            idea("old-raw", Stage::Captured, at(1)),
            idea("proto", Stage::InWork(Step::Prototyping), at(10)),
            idea("new-raw", Stage::Captured, at(15)),
        ],
        &[],
    );
    let ids: Vec<_> = merged.iter().map(|idea| idea.id.as_str()).collect();
    assert_eq!(ids, ["new-raw", "proto", "old-raw", "promoted", "parked"]);
}

#[test]
fn watcher_changes_under_the_folder_or_snapshot_reload() {
    let mut changes = crate::Changes::default();
    assert!(!changed(&changes));
    changes.changed.insert(format!("{FOLDER}/2026-12-17-x.md"));
    assert!(changed(&changes));
    let mut changes = crate::Changes::default();
    changes
        .changed
        .insert(crate::ideas_ranked::SNAPSHOT_PATH.into());
    assert!(changed(&changes));
    let mut changes = crate::Changes::default();
    changes.changed.insert("state/dev/other.md".into());
    assert!(!changed(&changes));
}
