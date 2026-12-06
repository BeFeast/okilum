use std::sync::OnceLock;

use tantivy::tokenizer::TextAnalyzer;

use crate::analyzer::{analyze_query_terms, build_analyzer};

const EQUIVALENT_TERMS: &[&str] = &[
    "ипотека mortgage משכנתא",
    "подписка subscription",
    "кровь blood",
    "musicman ebmm",
    "выплата платеж repayment",
    "отчет report",
    "архитектура architecture",
    "выгрузка export scrape",
    "струна string",
    "неделя week weekly",
    "новости news",
    "решили решение decision decided",
    "перейти переход transition",
    "концепция concept",
    "цвет color colour",
    "шрифт font",
    "запускается запуск start launch",
    "бюджет budget",
    "профиль profile",
    "хост host",
    "реестр register",
    "установлен install",
    "конфигурация configuration",
    "ссылка link",
    "сеть network",
    "инвентарь inventory",
    "развертывание deployment",
];

pub(crate) fn term_groups(terms: &[String], expand: bool) -> Vec<Vec<&str>> {
    if !expand {
        return terms.iter().map(|term| vec![term.as_str()]).collect();
    }

    static GROUPS: OnceLock<Vec<Vec<String>>> = OnceLock::new();
    let vocabulary = GROUPS.get_or_init(|| {
        let mut analyzer = build_analyzer();
        EQUIVALENT_TERMS
            .iter()
            .map(|text| analyze_query_terms(&mut analyzer, text))
            .collect()
    });

    let mut groups: Vec<Vec<&str>> = Vec::new();
    for term in terms {
        if groups.iter().any(|group| group.contains(&term.as_str())) {
            continue;
        }
        let mut group = vec![term.as_str()];
        if let Some(alternatives) = vocabulary.iter().find(|group| group.contains(term)) {
            group.extend(
                alternatives
                    .iter()
                    .filter(|alt| *alt != term)
                    .map(String::as_str),
            );
        }
        groups.push(group);
    }
    groups
}

pub(crate) fn document_intent(text: &str) -> Option<&'static str> {
    text.split(|character: char| !character.is_alphabetic())
        .find_map(|word| {
            let lower = word.to_lowercase().replace('ё', "е");
            if lower.starts_with("отчет") || matches!(lower.as_str(), "report" | "reports") {
                Some("report")
            } else if lower.starts_with("решил") || matches!(lower.as_str(), "decision" | "decided")
            {
                Some("decision")
            } else {
                None
            }
        })
}

pub(crate) fn document_factor(
    path: &str,
    layer: &str,
    kind: &str,
    intent: Option<&str>,
    focused: bool,
) -> f32 {
    let mut factor = 1.0;
    if layer == "sources" || path.contains("/ops/") || path.ends_with("/AGENTS.md") {
        factor *= 0.72;
    }
    if let Some(intent) = intent {
        if kind == intent
            || path
                .split('/')
                .any(|part| part.strip_suffix('s') == Some(intent))
        {
            factor *= 1.45;
        }
    }
    if focused {
        if (layer == "state" && path.ends_with("/@index.md"))
            || path.split('/').any(|part| part == "runbooks")
        {
            factor *= 1.22;
        } else if layer == "knowledge" {
            factor *= 1.10;
        }
    }
    factor
}

pub(crate) fn title_factor(analyzer: &mut TextAnalyzer, title: &str, groups: &[Vec<&str>]) -> f32 {
    let (main, qualifier) = title
        .strip_suffix(')')
        .and_then(|title| title.rsplit_once('('))
        .unwrap_or((title, ""));
    let title_terms = analyze_query_terms(analyzer, main);
    let Some(lead) = title_terms.first() else {
        return 1.0;
    };
    let matches =
        |group: &[&str], terms: &[String]| terms.iter().any(|term| group.contains(&term.as_str()));
    if groups.len() == 2 {
        if groups[0][0] == lead {
            return 1.4;
        }
        if groups[1][0] == lead {
            return 1.2;
        }
    }
    if groups.len() > 2
        && groups
            .iter()
            .map(|group| group[0])
            .find(|term| term.len() >= 3 && term.is_ascii())
            == Some(lead.as_str())
        && groups
            .iter()
            .any(|group| group[0].chars().any(|ch| ('а'..='я').contains(&ch)))
        && groups
            .iter()
            .filter(|group| matches(group, &title_terms))
            .count()
            == 1
    {
        return 1.35;
    }
    // A qualifier often names a dependency. If that is the only part of
    // the title that matches, prefer notes about the subject itself.
    if !qualifier.is_empty() && groups.len() >= 2 {
        let qualifier_terms = analyze_query_terms(analyzer, qualifier);
        if groups.iter().all(|group| !matches(group, &title_terms))
            && groups
                .iter()
                .filter(|group| matches(group, &qualifier_terms))
                .count()
                >= 2
        {
            return 0.8;
        }
    }
    1.0
}

pub(crate) fn has_title_lead(
    analyzer: &mut TextAnalyzer,
    title: &str,
    groups: &[Vec<&str>],
) -> bool {
    analyze_query_terms(analyzer, title)
        .first()
        .is_some_and(|lead| groups.iter().any(|group| group[0] == lead))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_are_one_evidence_group_with_exact_spelling_first() {
        let mut analyzer = build_analyzer();
        let terms = analyze_query_terms(&mut analyzer, "משכנתא mortgage ипотеки schedule");
        let groups = term_groups(&terms, true);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0][0], "משכנתא");
        assert_eq!(groups[0].len(), 3);
        assert_eq!(groups[1], ["schedul"]);
        assert_eq!(term_groups(&terms, false).len(), 4);
    }

    #[test]
    fn entry_point_boost_requires_topic_match() {
        let note = "state/project/example/@index.md";
        assert_eq!(document_factor(note, "state", "", None, false), 1.0);
        assert!(document_factor(note, "state", "", None, true) > 1.0);
        assert!(document_factor("sources/report.md", "sources", "", None, true) < 1.0);
    }

    #[test]
    fn titles_distinguish_a_subject_from_a_trailing_qualifier() {
        let mut analyzer = build_analyzer();
        let terms = analyze_query_terms(&mut analyzer, "stage piano");
        let groups = term_groups(&terms, true);
        assert!(title_factor(&mut analyzer, "Piano maintenance", &groups) > 1.0);
        assert!(title_factor(&mut analyzer, "Set list (stage piano)", &groups) < 1.0);
        assert_eq!(
            title_factor(&mut analyzer, "Maintenance (piano)", &groups),
            1.0
        );
    }

    #[test]
    fn mixed_language_lookup_uses_the_first_latin_subject() {
        let mut analyzer = build_analyzer();
        let terms = analyze_query_terms(&mut analyzer, "где каталог Aria в Render");
        let groups = term_groups(&terms, true);
        assert!(title_factor(&mut analyzer, "Aria documentation", &groups) > 1.0);
        assert_eq!(
            title_factor(&mut analyzer, "Render documentation", &groups),
            1.0
        );
    }
}
