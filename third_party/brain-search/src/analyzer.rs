//! Multilingual (Russian + English) text analyzer for Tantivy.

use rust_stemmers::{Algorithm, Stemmer};
use tantivy::tokenizer::{
    LowerCaser, RemoveLongFilter, SimpleTokenizer, StopWordFilter, TextAnalyzer, Token,
    TokenFilter, TokenStream, Tokenizer,
};

pub const ANALYZER_NAME: &str = "ru_en_v2";

/// Normalizes Cyrillic `ё` to `е` so queries and documents match regardless of diaeresis.
#[derive(Clone, Default)]
pub struct YoNormalizer;

impl TokenFilter for YoNormalizer {
    type Tokenizer<T: Tokenizer> = YoTokenizer<T>;

    fn transform<T: Tokenizer>(self, tokenizer: T) -> Self::Tokenizer<T> {
        YoTokenizer { inner: tokenizer }
    }
}

#[derive(Clone)]
pub struct YoTokenizer<T> {
    inner: T,
}

impl<T: Tokenizer> Tokenizer for YoTokenizer<T> {
    type TokenStream<'a> = YoTokenStream<T::TokenStream<'a>>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        YoTokenStream {
            inner: self.inner.token_stream(text),
        }
    }
}

pub struct YoTokenStream<S> {
    inner: S,
}

impl<S: TokenStream> TokenStream for YoTokenStream<S> {
    fn advance(&mut self) -> bool {
        if !self.inner.advance() {
            return false;
        }
        let token = self.inner.token_mut();
        if token.text.contains('ё') {
            token.text = token.text.replace('ё', "е");
        }
        true
    }

    fn token(&self) -> &Token {
        self.inner.token()
    }

    fn token_mut(&mut self) -> &mut Token {
        self.inner.token_mut()
    }
}

#[derive(Clone)]
struct ScriptStemmer<T> {
    inner: T,
}

impl TokenFilter for ScriptStemmer<()> {
    type Tokenizer<T: Tokenizer> = ScriptStemmer<T>;

    fn transform<T: Tokenizer>(self, tokenizer: T) -> Self::Tokenizer<T> {
        ScriptStemmer { inner: tokenizer }
    }
}

pub struct ScriptStemStream<S> {
    inner: S,
    russian: Stemmer,
    english: Stemmer,
}

impl<T: Tokenizer> Tokenizer for ScriptStemmer<T> {
    type TokenStream<'a> = ScriptStemStream<T::TokenStream<'a>>;

    fn token_stream<'a>(&'a mut self, text: &'a str) -> Self::TokenStream<'a> {
        ScriptStemStream {
            inner: self.inner.token_stream(text),
            russian: Stemmer::create(Algorithm::Russian),
            english: Stemmer::create(Algorithm::English),
        }
    }
}

impl<S: TokenStream> TokenStream for ScriptStemStream<S> {
    fn advance(&mut self) -> bool {
        if !self.inner.advance() {
            return false;
        }
        let text = &mut self.inner.token_mut().text;
        let stemmer = if text.chars().all(|ch| ('а'..='я').contains(&ch)) {
            &self.russian
        } else if text.bytes().all(|byte| byte.is_ascii_lowercase()) {
            &self.english
        } else {
            return true;
        };
        if let std::borrow::Cow::Owned(stem) = stemmer.stem(text) {
            *text = stem;
        }
        true
    }

    fn token(&self) -> &Token {
        self.inner.token()
    }

    fn token_mut(&mut self) -> &mut Token {
        self.inner.token_mut()
    }
}

/// Build the Russian + English stemming analyzer with RU/EN stopword removal.
pub fn build_analyzer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(64))
        .filter(LowerCaser)
        .filter(YoNormalizer)
        .filter(StopWordFilter::remove(stop_words()))
        .filter(ScriptStemmer { inner: () })
        .build()
}

/// Tokenize a query string into deduplicated stemmed terms using the same analyzer.
pub fn analyze_query_terms(analyzer: &mut TextAnalyzer, query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut stream = analyzer.token_stream(query);
    while stream.advance() {
        let text = stream.token().text.as_str();
        if text.is_empty() {
            continue;
        }
        if !terms.iter().any(|existing: &String| existing == text) {
            terms.push(text.to_owned());
        }
    }
    terms
}

fn stop_words() -> Vec<String> {
    const WORDS: &[&str] = &[
        // English
        "a",
        "an",
        "and",
        "are",
        "as",
        "at",
        "be",
        "been",
        "being",
        "by",
        "can",
        "could",
        "did",
        "do",
        "does",
        "doing",
        "for",
        "from",
        "get",
        "got",
        "had",
        "has",
        "have",
        "having",
        "he",
        "her",
        "here",
        "hers",
        "him",
        "his",
        "how",
        "i",
        "if",
        "in",
        "into",
        "is",
        "it",
        "its",
        "just",
        "like",
        "many",
        "may",
        "me",
        "might",
        "more",
        "most",
        "my",
        "no",
        "nor",
        "not",
        "now",
        "of",
        "on",
        "one",
        "only",
        "or",
        "other",
        "our",
        "ours",
        "out",
        "over",
        "own",
        "same",
        "she",
        "should",
        "so",
        "some",
        "such",
        "than",
        "that",
        "the",
        "their",
        "theirs",
        "them",
        "then",
        "there",
        "these",
        "they",
        "this",
        "those",
        "through",
        "to",
        "too",
        "under",
        "until",
        "up",
        "very",
        "was",
        "we",
        "were",
        "what",
        "when",
        "where",
        "which",
        "while",
        "who",
        "whom",
        "why",
        "will",
        "with",
        "would",
        "you",
        "your",
        "yours",
        "about",
        "after",
        "all",
        "also",
        "any",
        "because",
        "before",
        "between",
        "both",
        "but",
        "each",
        "few",
        "use",
        "used",
        "using",
        "want",
        // Russian (normalized ё -> е)
        "а",
        "без",
        "более",
        "больше",
        "будет",
        "будто",
        "бы",
        "был",
        "была",
        "были",
        "было",
        "быть",
        "в",
        "вам",
        "вас",
        "ведь",
        "весь",
        "во",
        "вот",
        "впрочем",
        "все",
        "всего",
        "всех",
        "всю",
        "вы",
        "где",
        "да",
        "даже",
        "два",
        "для",
        "до",
        "другой",
        "его",
        "ее",
        "ей",
        "ему",
        "если",
        "есть",
        "еще",
        "ж",
        "же",
        "за",
        "зачем",
        "здесь",
        "и",
        "из",
        "или",
        "им",
        "иногда",
        "их",
        "к",
        "как",
        "какая",
        "какие",
        "каким",
        "каких",
        "какое",
        "какой",
        "когда",
        "конечно",
        "кто",
        "куда",
        "ли",
        "либо",
        "лучше",
        "между",
        "меня",
        "мне",
        "много",
        "может",
        "можно",
        "мой",
        "моя",
        "мы",
        "на",
        "над",
        "надо",
        "наконец",
        "нам",
        "нас",
        "наш",
        "наша",
        "наше",
        "нашем",
        "наши",
        "не",
        "него",
        "нее",
        "ней",
        "нельзя",
        "нет",
        "ни",
        "нибудь",
        "никогда",
        "ним",
        "них",
        "ничего",
        "но",
        "ну",
        "о",
        "об",
        "один",
        "он",
        "она",
        "они",
        "опять",
        "от",
        "перед",
        "по",
        "под",
        "после",
        "потом",
        "потому",
        "почти",
        "почему",
        "при",
        "про",
        "раз",
        "разве",
        "с",
        "сам",
        "свое",
        "свой",
        "свою",
        "себе",
        "себя",
        "сейчас",
        "со",
        "совсем",
        "так",
        "также",
        "такой",
        "там",
        "тебя",
        "тем",
        "теперь",
        "то",
        "тогда",
        "того",
        "тоже",
        "только",
        "том",
        "тот",
        "три",
        "тут",
        "ты",
        "у",
        "уж",
        "уже",
        "хорошо",
        "хоть",
        "чего",
        "чем",
        "через",
        "что",
        "чтоб",
        "чтобы",
        "чуть",
        "эта",
        "эти",
        "этим",
        "этих",
        "это",
        "этого",
        "этой",
        "этом",
        "этот",
        "эту",
        "я",
    ];
    WORDS.iter().map(|w| (*w).to_owned()).collect()
}
