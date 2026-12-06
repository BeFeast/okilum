use std::sync::OnceLock;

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
}
