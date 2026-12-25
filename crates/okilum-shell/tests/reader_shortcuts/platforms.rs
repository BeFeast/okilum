//! Default shortcuts of every platform, compared on whichever one runs the
//! test (#4333).
//!
//! `cfg` compiles only the running platform's bindings into a keymap, so a
//! check on the live keymap cannot see the other two: Ctrl+Shift+A was Open in
//! terminal and Open in default editor on Windows, and Queue edit on Linux
//! too, while every Linux and macOS run passed. This reads the binding sources
//! instead and evaluates `cfg`, `cfg!`, constants and loops for each platform.
//! A key, action or context it cannot evaluate fails the test, and the result
//! for the running platform must contain the whole live keymap.
use super::tests::reader_keymap;
use gpui::{KeyBindingContextPredicate, KeyContext, TestAppContext};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::Bound::{Excluded, Unbounded};
use std::path::{Path, PathBuf};
use syn::parse::Parser as _;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, Expr, Lit, Meta, Pat, Stmt, Token};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Platform {
    Linux,
    MacOs,
    Windows,
}

const PLATFORMS: [Platform; 3] = [Platform::Linux, Platform::MacOs, Platform::Windows];

/// Focus paths the app draws, outermost first. Two bindings overlap when some
/// path satisfies both contexts. A context no path satisfies fails the test.
const FOCUS_PATHS: &[&[&str]] = &[
    &["Reader"],
    &["Reader ReaderRead", "TextView"],
    &["Reader", "ReaderSource", "Input"],
    &["Reader", "ReaderSource", "TableGrid", "Input"],
    &["Reader ReaderHistory ReaderRead", "TextView"],
    &["Reader ReaderHistory", "ReaderHistory", "Input"],
    &["Reader ReaderCode", "ReaderStructure"],
    &["Reader ReaderCode", "Input"],
    &["Reader ReaderCode", "ViewerFind", "Input"],
    &["Reader ReaderCode", "ReaderDelimited", "DataTable"],
    &["Reader ReaderCode ReaderFileEdit", "ReaderSource", "Input"],
    &["Reader", "ReaderFile"],
    &["Reader", "ReaderFile ReaderPdf"],
    &["Reader", "ReaderFile", "VideoFullscreen"],
    &["Reader", "ReaderFile", "HarDetails"],
    &["Reader", "ReaderFile", "ReaderLog"],
    &["Reader", "ReaderFile", "ReaderLog", "Input"],
    &["Reader", "ReaderFile", "ReaderLog", "LogSaving", "Input"],
    &["Reader", "KubernetesWorkspaceList"],
    &["Reader", "ReaderTree"],
    &["Reader", "ReaderTree", "InlineRename", "Input"],
    &["Reader", "ReaderTree", "InlineCreate", "Input"],
    &["Reader", "NowFeed"],
    &["Reader", "ManagerModels", "Input"],
    &["Reader", "QuickOpen", "Input"],
    &["Reader", "ShortcutSheet", "Input"],
    &["Reader", "TitleNavMenu"],
    &["Reader", "ProjectsPicker", "Input"],
    &["Reader", "ProjectsPicker", "ProjectList"],
    &["Reader", "VaultSwitcher", "Input"],
    &["Reader", "CommandMenu", "Input"],
    &["Reader", "MoveFolderPicker", "Input"],
    &["Reader", "DraftTypePicker", "Input"],
    &["ReaderEntry"],
    &["ReaderEntry", "Input"],
    &["OkilumSettings", "SettingsSearch", "Input"],
    &["OkilumFeedbackWindow", "OkilumFeedback", "Input"],
    &["OkilumWorkspace"],
    &["OkilumWorkspace", "Input"],
];

/// Contexts that reach a binder as a parameter. A missing value shows up as a
/// live binding the evaluation lacks.
const PARAMETERS: &[(&str, &str, &[&str])] = &[
    (
        "find_binding",
        "context",
        &["ReaderCode", "ReaderCode > Input"],
    ),
    ("bind_reader_main_keys", "code_key_context", &["ReaderCode"]),
];

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Binding {
    key: String,
    action: String,
    /// The predicate source; `None` is the global context.
    context: Option<String>,
}

#[derive(Clone, Debug)]
enum Value {
    Text(String),
    Context(Option<String>),
    List(Vec<Value>),
    Bool(bool),
    Unknown,
}

struct Source {
    path: PathBuf,
    binds: bool,
    file: syn::File,
    items: Items,
}

/// Constants and functions a file declares.
#[derive(Default)]
struct Items {
    constants: Vec<syn::ItemConst>,
    functions: Vec<syn::ItemFn>,
}

impl<'ast> Visit<'ast> for Items {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
        self.constants.push(item.clone());
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.functions.push(item.clone());
        visit::visit_item_fn(self, item);
    }
}

fn last_segment(path: &syn::Path) -> String {
    path.segments.last().unwrap().ident.to_string()
}

fn is_test(attributes: &[Attribute]) -> bool {
    PLATFORMS
        .iter()
        .all(|platform| !enabled(attributes, *platform))
}

/// Whether every `#[cfg]` holds on `platform` in the shipped app.
fn enabled(attributes: &[Attribute], platform: Platform) -> bool {
    attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("cfg"))
        .all(|attribute| cfg_holds(&attribute.parse_args::<Meta>().unwrap(), platform))
}

fn cfg_holds(meta: &Meta, platform: Platform) -> bool {
    match meta {
        Meta::Path(path) => match last_segment(path).as_str() {
            "windows" => platform == Platform::Windows,
            "unix" => platform != Platform::Windows,
            "debug_assertions" => true,
            "test" => false,
            other => panic!("cfg({other}) is not evaluated"),
        },
        Meta::NameValue(pair) => {
            let Expr::Lit(syn::ExprLit {
                lit: Lit::Str(value),
                ..
            }) = &pair.value
            else {
                panic!("cfg value is not a string");
            };
            let value = value.value();
            match last_segment(&pair.path).as_str() {
                "target_os" => {
                    value
                        == match platform {
                            Platform::Linux => "linux",
                            Platform::MacOs => "macos",
                            Platform::Windows => "windows",
                        }
                }
                "feature" => !value.contains("test-support"),
                _ => false,
            }
        }
        Meta::List(list) => {
            let inner = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .unwrap();
            let mut inner = inner.iter().map(|meta| cfg_holds(meta, platform));
            match last_segment(&list.path).as_str() {
                "all" => inner.all(|holds| holds),
                "any" => inner.any(|holds| holds),
                "not" => !inner.next().unwrap(),
                other => panic!("cfg({other}(…)) is not evaluated"),
            }
        }
    }
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// Non-test sources that bind keys or declare what bindings name.
fn sources() -> Vec<Source> {
    fn walk(directory: &Path, found: &mut Vec<Source>) {
        let mut entries: Vec<_> = std::fs::read_dir(directory)
            .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            let test = name == "tests"
                || name.ends_with("_tests")
                || name.contains("fixture")
                || name.contains("harness");
            if test {
                continue;
            }
            if path.is_dir() {
                walk(&path, found);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let binds = text.contains("key_binding(") || text.contains("KeyBinding::new(");
            let declares = ["_KEY", "KEYS", "CONTEXT"]
                .iter()
                .any(|needle| text.contains(needle));
            if !binds && !declares {
                continue;
            }
            let file = syn::parse_file(&text)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let mut items = Items::default();
            items.visit_file(&file);
            found.push(Source {
                path,
                binds,
                file,
                items,
            });
        }
    }
    let root = repository();
    let mut found = Vec::new();
    let mut crates: Vec<_> = std::fs::read_dir(root.join("crates"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        // `okilum-gpui` defines `key_binding`; the PDF app is another program.
        .filter(|path| !path.ends_with("okilum-gpui") && !path.ends_with("okilum-pdf-app"))
        .map(|path| path.join("src"))
        .filter(|path| path.is_dir())
        .collect();
    crates.sort();
    for directory in crates {
        walk(&directory, &mut found);
    }
    found
}

/// Evaluates one file's binders for one platform.
struct Evaluator<'a> {
    sources: &'a [Source],
    source: &'a Source,
    platform: Platform,
    scopes: RefCell<Vec<HashMap<String, Value>>>,
    bindings: Vec<Binding>,
    unresolved: Vec<String>,
}

impl<'a> Evaluator<'a> {
    fn new(sources: &'a [Source], source: &'a Source, platform: Platform) -> Self {
        Self {
            sources,
            source,
            platform,
            scopes: RefCell::new(vec![HashMap::new()]),
            bindings: Vec::new(),
            unresolved: Vec::new(),
        }
    }

    /// The file's own declaration, else the only one in the sources.
    fn declared<T>(
        &self,
        all: impl Fn(&'a Items) -> &'a [T],
        matches: impl Fn(&T) -> bool,
    ) -> Option<&'a T> {
        if let Some(own) = all(&self.source.items).iter().find(|item| matches(item)) {
            return Some(own);
        }
        let mut found = self
            .sources
            .iter()
            .flat_map(|source| all(&source.items))
            .filter(|item| matches(item));
        let first = found.next()?;
        found.next().is_none().then_some(first)
    }

    fn bind(&self, pattern: &Pat, value: Value) {
        match pattern {
            Pat::Ident(name) => {
                let mut scopes = self.scopes.borrow_mut();
                scopes
                    .last_mut()
                    .unwrap()
                    .insert(name.ident.to_string(), value);
            }
            Pat::Type(typed) => self.bind(&typed.pat, value),
            Pat::Reference(reference) => self.bind(&reference.pat, value),
            Pat::Tuple(syn::PatTuple { elems, .. }) | Pat::Slice(syn::PatSlice { elems, .. }) => {
                let values = match value {
                    Value::List(values) if values.len() == elems.len() => values,
                    _ => vec![Value::Unknown; elems.len()],
                };
                for (pattern, value) in elems.iter().zip(values) {
                    self.bind(pattern, value);
                }
            }
            _ => {}
        }
    }

    fn scoped<T>(&self, run: impl FnOnce() -> T) -> T {
        self.scopes.borrow_mut().push(HashMap::new());
        let result = run();
        self.scopes.borrow_mut().pop();
        result
    }

    fn block(&self, block: &syn::Block) -> Value {
        self.scoped(|| {
            let mut last = Value::Unknown;
            for statement in &block.stmts {
                last = match statement {
                    Stmt::Local(local) => {
                        let value = local
                            .init
                            .as_ref()
                            .map_or(Value::Unknown, |init| self.value(&init.expr));
                        self.bind(&local.pat, value);
                        Value::Unknown
                    }
                    Stmt::Expr(expression, None) => self.value(expression),
                    _ => Value::Unknown,
                };
            }
            last
        })
    }

    fn name(&self, path: &syn::Path) -> Value {
        let name = last_segment(path);
        if path.segments.len() == 1 {
            let local = self
                .scopes
                .borrow()
                .iter()
                .rev()
                .find_map(|scope| scope.get(&name).cloned());
            if let Some(value) = local {
                return value;
            }
            if name == "None" {
                return Value::Context(None);
            }
        }
        let platform = self.platform;
        let constant = self.declared(
            |items| &items.constants,
            |item| item.ident == name.as_str() && enabled(&item.attrs, platform),
        );
        constant.map_or(Value::Unknown, |item| self.value(&item.expr))
    }

    fn value(&self, expression: &Expr) -> Value {
        match expression {
            Expr::Lit(literal) => match &literal.lit {
                Lit::Str(text) => Value::Text(text.value()),
                _ => Value::Unknown,
            },
            Expr::Path(path) => self.name(&path.path),
            Expr::Reference(reference) => self.value(&reference.expr),
            Expr::Paren(inner) => self.value(&inner.expr),
            Expr::Group(inner) => self.value(&inner.expr),
            Expr::Block(block) => self.block(&block.block),
            Expr::Array(syn::ExprArray { elems, .. })
            | Expr::Tuple(syn::ExprTuple { elems, .. }) => {
                Value::List(elems.iter().map(|element| self.value(element)).collect())
            }
            Expr::If(branch) => match (self.value(&branch.cond), &branch.else_branch) {
                (Value::Bool(true), _) => self.block(&branch.then_branch),
                (Value::Bool(false), Some((_, otherwise))) => self.value(otherwise),
                _ => Value::Unknown,
            },
            Expr::Index(index) => {
                let position = match &*index.index {
                    Expr::Lit(syn::ExprLit {
                        lit: Lit::Int(position),
                        ..
                    }) => position.base10_parse::<usize>().unwrap(),
                    _ => return Value::Unknown,
                };
                match self.value(&index.expr) {
                    Value::List(values) => values[position].clone(),
                    _ => Value::Unknown,
                }
            }
            Expr::MethodCall(call) => {
                let receiver = self.value(&call.receiver);
                match (call.method.to_string().as_str(), receiver) {
                    ("iter" | "into_iter", list @ Value::List(_)) => list,
                    ("enumerate", Value::List(values)) => Value::List(
                        values
                            .into_iter()
                            .map(|value| Value::List(vec![Value::Unknown, value]))
                            .collect(),
                    ),
                    _ => Value::Unknown,
                }
            }
            Expr::Macro(call) => match last_segment(&call.mac.path).as_str() {
                "cfg" => {
                    let meta = call.mac.parse_body::<Meta>().unwrap();
                    Value::Bool(cfg_holds(&meta, self.platform))
                }
                "format" => self.format(&call.mac),
                _ => Value::Unknown,
            },
            Expr::Call(call) => self.call(call),
            _ => Value::Unknown,
        }
    }

    /// `format!` with `{NAME}` holes only.
    fn format(&self, call: &syn::Macro) -> Value {
        let Ok(template) = call.parse_body::<syn::LitStr>() else {
            return Value::Unknown;
        };
        let template = template.value();
        let mut text = String::new();
        let mut rest = template.as_str();
        while let Some((before, hole)) = rest.split_once('{') {
            let (name, after) = hole.split_once('}').unwrap();
            let Ok(path) = syn::parse_str::<syn::Path>(name) else {
                return Value::Unknown;
            };
            let Value::Text(value) = self.name(&path) else {
                return Value::Unknown;
            };
            text += before;
            text += &value;
            rest = after;
        }
        Value::Text(text + rest)
    }

    /// `Some(context)`, or a `const fn` such as `windows_key`.
    fn call(&self, call: &syn::ExprCall) -> Value {
        let Expr::Path(function) = &*call.func else {
            return Value::Unknown;
        };
        let name = last_segment(&function.path);
        if name == "Some" {
            return match self.value(&call.args[0]) {
                Value::Text(context) => Value::Context(Some(context)),
                _ => Value::Unknown,
            };
        }
        let function = self.declared(
            |items| &items.functions,
            |item| item.sig.constness.is_some() && item.sig.ident == name.as_str(),
        );
        let Some(function) = function else {
            return Value::Unknown;
        };
        let arguments: Vec<_> = call.args.iter().map(|value| self.value(value)).collect();
        self.scoped(|| {
            for (input, value) in function.sig.inputs.iter().zip(arguments) {
                if let syn::FnArg::Typed(input) = input {
                    self.bind(&input.pat, value);
                }
            }
            self.block(&function.block)
        })
    }

    /// The action's type name: `Heading1`, or `OpenRecent` for `OpenRecent(1)`.
    fn action(expression: &Expr) -> Option<String> {
        match expression {
            Expr::Path(path) => Some(last_segment(&path.path)),
            Expr::Struct(value) => Some(last_segment(&value.path)),
            Expr::Call(call) => Self::action(&call.func),
            _ => None,
        }
    }

    fn record(&mut self, call: &syn::ExprCall) {
        let key = self.value(&call.args[0]);
        let action = Self::action(&call.args[1]);
        let context = self.value(&call.args[2]);
        match (key, action, context) {
            (Value::Text(key), Some(action), Value::Context(context)) => {
                self.bindings.push(Binding {
                    key: normalize(&key, self.platform),
                    action,
                    context,
                });
            }
            (key, action, context) => self.unresolved.push(format!(
                "{}: {key:?}, {action:?}, {context:?}",
                self.source.path.display(),
            )),
        }
    }
}

impl<'ast> Visit<'ast> for Evaluator<'_> {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if enabled(&item.attrs, self.platform) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !enabled(&item.attrs, self.platform) {
            return;
        }
        let name = item.sig.ident.to_string();
        let parameter = PARAMETERS.iter().find(|(function, ..)| *function == name);
        let runs = parameter.map_or(1, |(.., values)| values.len());
        for run in 0..runs {
            self.scopes.borrow_mut().push(HashMap::new());
            for input in &item.sig.inputs {
                if let syn::FnArg::Typed(input) = input {
                    self.bind(&input.pat, Value::Unknown);
                }
            }
            if let Some((_, parameter, values)) = parameter {
                self.scopes
                    .borrow_mut()
                    .last_mut()
                    .unwrap()
                    .insert((*parameter).into(), Value::Text(values[run].into()));
            }
            visit::visit_item_fn(self, item);
            self.scopes.borrow_mut().pop();
        }
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        if enabled(&item.attrs, self.platform) {
            visit::visit_impl_item_fn(self, item);
        }
    }

    fn visit_block(&mut self, block: &'ast syn::Block) {
        self.scopes.borrow_mut().push(HashMap::new());
        visit::visit_block(self, block);
        self.scopes.borrow_mut().pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if !enabled(&local.attrs, self.platform) {
            return;
        }
        visit::visit_local(self, local);
        let value = local
            .init
            .as_ref()
            .map_or(Value::Unknown, |init| self.value(&init.expr));
        self.bind(&local.pat, value);
    }

    fn visit_expr(&mut self, expression: &'ast Expr) {
        if enabled(expression_attributes(expression), self.platform) {
            visit::visit_expr(self, expression);
        }
    }

    fn visit_expr_if(&mut self, branch: &'ast syn::ExprIf) {
        match self.value(&branch.cond) {
            Value::Bool(true) => self.visit_block(&branch.then_branch),
            Value::Bool(false) => {
                if let Some((_, otherwise)) = &branch.else_branch {
                    self.visit_expr(otherwise);
                }
            }
            _ => visit::visit_expr_if(self, branch),
        }
    }

    fn visit_expr_for_loop(&mut self, each: &'ast syn::ExprForLoop) {
        let values = match self.value(&each.expr) {
            Value::List(values) => values,
            _ => vec![Value::Unknown],
        };
        for value in values {
            self.scopes.borrow_mut().push(HashMap::new());
            self.bind(&each.pat, value);
            self.visit_block(&each.body);
            self.scopes.borrow_mut().pop();
        }
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        if last_segment(&call.path) != "vec" {
            return;
        }
        let elements = Punctuated::<Expr, Token![,]>::parse_terminated;
        for element in elements.parse2(call.tokens.clone()).iter().flatten() {
            // The elements do not outlive this call, so they get a visitor of
            // their own with the same scopes.
            let mut nested = Evaluator::new(self.sources, self.source, self.platform);
            nested.scopes = RefCell::new(self.scopes.borrow().clone());
            nested.visit_expr(element);
            self.bindings.append(&mut nested.bindings);
            self.unresolved.append(&mut nested.unresolved);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
        if let Expr::Path(function) = &*call.func {
            let segments = &function.path.segments;
            let name = last_segment(&function.path);
            let binds = name == "key_binding"
                || (name == "new"
                    && segments.len() > 1
                    && segments[segments.len() - 2].ident == "KeyBinding");
            if binds && call.args.len() == 3 {
                self.record(call);
            }
        }
        visit::visit_expr_call(self, call);
    }
}

fn expression_attributes(expression: &Expr) -> &[Attribute] {
    match expression {
        Expr::Array(value) => &value.attrs,
        Expr::Block(value) => &value.attrs,
        Expr::Call(value) => &value.attrs,
        Expr::ForLoop(value) => &value.attrs,
        Expr::If(value) => &value.attrs,
        Expr::Macro(value) => &value.attrs,
        Expr::MethodCall(value) => &value.attrs,
        _ => &[],
    }
}

/// One spelling per chord: modifiers in a fixed order, `secondary` resolved.
fn normalize(chord: &str, platform: Platform) -> String {
    assert!(!chord.contains(' '), "sequence {chord} is not compared");
    let mut held = BTreeSet::new();
    let mut rest = chord;
    // `ctrl--` is Ctrl and the minus key, so the last part keeps its dash.
    while let Some((modifier, key)) = rest
        .split_once('-')
        .filter(|(modifier, key)| !modifier.is_empty() && !key.is_empty())
    {
        held.insert(match (modifier, platform) {
            ("secondary", Platform::MacOs) | ("cmd" | "super" | "win", _) => "cmd",
            ("secondary" | "ctrl", _) => "ctrl",
            ("alt", _) => "alt",
            ("shift", _) => "shift",
            (other, _) => panic!("modifier {other} in {chord}"),
        });
        rest = key;
    }
    let held: String = held.iter().map(|modifier| format!("{modifier}-")).collect();
    held + rest
}

fn bindings(sources: &[Source], platform: Platform) -> Vec<Binding> {
    let mut found = Vec::new();
    let mut unresolved = Vec::new();
    for source in sources.iter().filter(|source| source.binds) {
        let mut evaluator = Evaluator::new(sources, source, platform);
        evaluator.visit_file(&source.file);
        found.append(&mut evaluator.bindings);
        unresolved.append(&mut evaluator.unresolved);
    }
    assert!(
        unresolved.is_empty(),
        "{platform:?} bindings that could not be evaluated:\n{}",
        unresolved.join("\n")
    );
    found
}

fn focus_path(path: &[&str]) -> Vec<KeyContext> {
    path.iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect()
}

fn applies(binding: &Binding, path: &[KeyContext]) -> bool {
    binding.context.as_ref().is_none_or(|context| {
        let context = KeyBindingContextPredicate::parse(context).unwrap();
        context.depth_of(path).is_some()
    })
}

/// Pairs of commands that share a chord somewhere, by why that is accepted.
const ACCEPTED: &[(&str, &[(&str, &str)])] = &[
    (
        "a focused inner surface answers its own key instead of the Reader",
        &[
            ("CloseFolderPicker", "Dismiss"),
            ("CloseSettings", "LeaveSettingsSearch"),
            ("CloseTypePicker", "Dismiss"),
            ("Dismiss", "DismissManagerModel"),
            ("Dismiss", "DismissProjects"),
            ("Dismiss", "DismissVaults"),
            ("Dismiss", "ExitVideoFullscreen"),
            ("Dismiss", "MenuDismiss"),
            ("FindInNote", "FocusLogFilter"),
            ("HistoryBack", "InvestigationBack"),
            ("HistoryBack", "TreeCollapseSubtree"),
            ("HistoryForward", "TreeExpandSubtree"),
            ("HistoryVersionNext", "ReaderScrollDown"),
            ("HistoryVersionPrevious", "ReaderScrollUp"),
            ("ListNext", "SelectNextResource"),
            ("ListNext", "TreeOpen"),
            ("ListPrev", "SelectPreviousResource"),
            ("NavMenuCycleNext", "RecentOlder"),
            ("NavMenuCyclePrevious", "RecentNewer"),
            ("NextMark", "RenameNote"),
            ("PdfZoomFit", "Reset"),
            ("PdfZoomIn", "ZoomIn"),
            ("PdfZoomOut", "ZoomOut"),
        ],
    ),
    (
        "the first passes the key on where it does not apply (#1642, code comments)",
        &[
            ("OpenRenderedBlock", "RenameNote"),
            ("ToggleCodeComment", "ToggleShortcutSheet"),
        ],
    ),
    (
        "real collisions this test found, not fixed with #4333: Ctrl+Shift+C while editing a \
         code file, and Option+Command+C in Read mode on macOS",
        &[
            ("CopyAsMarkdown", "CopyNode"),
            ("CopyVaultPath", "CopyWithFormatting"),
        ],
    ),
];

#[test]
fn issue4333_no_two_commands_share_a_default_on_any_platform() {
    let sources = sources();
    let paths: Vec<_> = FOCUS_PATHS.iter().map(|path| focus_path(path)).collect();
    let mut accepted: BTreeSet<_> = ACCEPTED.iter().flat_map(|(_, pairs)| *pairs).collect();
    let known = accepted.clone();
    let mut shared = BTreeMap::new();
    for platform in PLATFORMS {
        let all = bindings(&sources, platform);
        assert!(all.len() > 200, "{platform:?}: {} bindings", all.len());
        for binding in &all {
            assert!(
                paths.iter().any(|path| applies(binding, path)),
                "add a focus path for {binding:?}"
            );
        }
        for (path, contexts) in FOCUS_PATHS.iter().zip(&paths) {
            let mut chords: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
            for binding in all.iter().filter(|binding| applies(binding, contexts)) {
                let actions = chords.entry(&binding.key).or_default();
                actions.insert(&binding.action);
            }
            for (key, actions) in chords {
                for first in &actions {
                    for second in actions.range::<&str, _>((Excluded(first), Unbounded)) {
                        let pair = (*first, *second);
                        if known.contains(&pair) {
                            accepted.retain(|accepted| **accepted != pair);
                        } else {
                            let place = format!("{platform:?} {key}: {first} and {second}");
                            shared.entry(place).or_insert(path.join(" > "));
                        }
                    }
                }
            }
        }
    }
    assert!(shared.is_empty(), "shared shortcuts: {shared:#?}");
    assert!(accepted.is_empty(), "no longer shared: {accepted:?}");
}

/// The evaluation is trusted for other platforms because, for this one, it
/// finds every binding the app really installs.
#[gpui::test]
fn issue4333_evaluated_bindings_contain_the_live_keymap(cx: &mut TestAppContext) {
    let platform = if cfg!(target_os = "macos") {
        Platform::MacOs
    } else {
        Platform::Linux
    };
    let parsed = |context: &str| KeyBindingContextPredicate::parse(context).unwrap();
    let evaluated = bindings(&sources(), platform);
    let keymap = reader_keymap(cx);
    assert!(keymap.bindings().len() > 200, "positive control");
    let missing: Vec<_> = keymap
        .bindings()
        .filter(|live| {
            !evaluated.iter().any(|binding| {
                binding.key == live_key(live)
                    && live.action().name().rsplit("::").next() == Some(&binding.action)
                    && binding.context.as_deref().map(parsed)
                        == live.predicate().map(|context| (*context).clone())
            })
        })
        .map(|live| format!("{} {}", live_key(live), live.action().name()))
        .collect();
    assert!(missing.is_empty(), "not evaluated: {missing:?}");
}

/// A live binding's chord in the spelling of [`normalize`].
fn live_key(binding: &gpui::KeyBinding) -> String {
    let [stroke] = binding.keystrokes() else {
        panic!("sequences are not compared");
    };
    let modifiers = stroke.modifiers();
    let mut key = String::new();
    for (held, name) in [
        (modifiers.alt, "alt-"),
        (modifiers.platform, "cmd-"),
        (modifiers.control, "ctrl-"),
        (modifiers.shift, "shift-"),
    ] {
        if held {
            key += name;
        }
    }
    key + stroke.key()
}
