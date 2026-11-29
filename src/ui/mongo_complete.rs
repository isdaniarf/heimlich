use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use futures::FutureExt as _;
use futures::future::Shared;
use gpui_kit::component::input::{
    CompletionProvider, InputState, Rope, RopeExt as _, highlight_contains,
};
use gpui_kit::{App, Entity, Task, Window};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionItemKind, CompletionResponse, CompletionTextEdit,
    CompletionTriggerKind, TextEdit,
};

use crate::db::mongo_shell::{COLLECTION_METHODS, CURSOR_METHODS, DATABASE_METHODS, starts_statement};
use crate::db::shell_json::{regex_end, starts_regex};
use crate::db::Session;
use crate::state::{AppState, run_db};

const MAX_ITEMS: usize = 60;
const MAX_TRIGGER_CHARS: usize = 2;

const QUERY_OPERATORS: &[&str] = &[
    "$eq", "$ne", "$gt", "$gte", "$lt", "$lte", "$in", "$nin", "$and", "$or", "$nor", "$not",
    "$exists", "$type", "$regex", "$options", "$expr", "$elemMatch", "$size", "$all", "$mod",
    "$text", "$search",
];

const UPDATE_OPERATORS: &[&str] = &[
    "$set", "$unset", "$inc", "$mul", "$min", "$max", "$rename", "$setOnInsert", "$currentDate",
    "$push", "$pull", "$addToSet", "$pop", "$pullAll",
];

const STAGE_OPERATORS: &[&str] = &[
    "$match", "$project", "$group", "$sort", "$limit", "$skip", "$unwind", "$lookup", "$addFields",
    "$set", "$unset", "$count", "$facet", "$replaceRoot", "$sample", "$sortByCount", "$bucket",
    "$unionWith", "$out", "$merge",
];

const EXPRESSION_OPERATORS: &[&str] = &[
    "$sum", "$avg", "$min", "$max", "$first", "$last", "$push", "$addToSet", "$count", "$cond",
    "$ifNull", "$concat", "$toString", "$toInt", "$toDate", "$dateToString", "$size", "$map",
    "$filter", "$arrayElemAt", "$add", "$subtract", "$multiply", "$divide", "$eq", "$ne", "$gt",
    "$gte", "$lt", "$lte", "$in", "$and", "$or", "$not", "$exists", "$regex", "$elemMatch",
];

const VALUE_HELPERS: &[(&str, &str)] = &[
    ("ObjectId", "ObjectId(\""),
    ("ISODate", "ISODate(\""),
    ("NumberLong", "NumberLong("),
    ("NumberInt", "NumberInt("),
    ("NumberDecimal", "NumberDecimal(\""),
    ("UUID", "UUID(\""),
    ("true", "true"),
    ("false", "false"),
    ("null", "null"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operators {
    None,
    Query,
    Update,
    Stage,
    Expression,
}

impl Operators {
    fn names(self) -> &'static [&'static str] {
        match self {
            Operators::None => &[],
            Operators::Query => QUERY_OPERATORS,
            Operators::Update => UPDATE_OPERATORS,
            Operators::Stage => STAGE_OPERATORS,
            Operators::Expression => EXPRESSION_OPERATORS,
        }
    }

    fn allows_fields(self) -> bool {
        !matches!(self, Operators::Update | Operators::Stage)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Suggest {
    Nothing,
    Statement,
    Databases,
    ShowTargets,
    DatabaseMembers {
        database: Option<String>,
    },
    Collections {
        database: Option<String>,
    },
    CollectionMethods,
    CursorMethods,
    Keys {
        database: Option<String>,
        collection: Option<String>,
        operators: Operators,
    },
    FieldText {
        database: Option<String>,
        collection: Option<String>,
        reference: bool,
    },
    Values,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Analysis {
    pub suggest: Suggest,
    pub prefix: String,
    pub used_database: Option<String>,
}

#[derive(Default)]
struct Scan {
    statement_start: usize,
    stack: Vec<(char, usize)>,
    string: Option<usize>,
    in_comment: bool,
    used_database: Option<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Target {
    database: Option<String>,
    collection: Option<String>,
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn is_simple_name(name: &str) -> bool {
    name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && name.chars().next().is_some_and(|c| !c.is_ascii_digit())
}

fn quote_end(chars: &[char], start: usize) -> Option<usize> {
    let quote = chars[start];
    let mut index = start + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            c if c == quote => return Some(index + 1),
            _ => index += 1,
        }
    }
    None
}

fn skip_space(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    index
}

fn note_use(statement: &[char], used: &mut Option<String>) {
    let text: String = statement.iter().collect();
    if let Some(name) = text.trim().strip_prefix("use ") {
        let name = name.trim().trim_matches(|c| c == '"' || c == '\'');
        if !name.is_empty() {
            *used = Some(name.to_string());
        }
    }
}

fn scan(chars: &[char]) -> Scan {
    let mut scan = Scan::default();
    let mut previous: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' || c == '\'' || c == '`' {
            match quote_end(chars, index) {
                Some(end) => {
                    index = end;
                    previous = Some('"');
                    continue;
                }
                None => {
                    scan.string = Some(index + 1);
                    return scan;
                }
            }
        }
        if c == '/' && chars.get(index + 1) == Some(&'/') {
            match chars[index..].iter().position(|&c| c == '\n') {
                Some(offset) => {
                    index += offset;
                    continue;
                }
                None => {
                    scan.in_comment = true;
                    return scan;
                }
            }
        }
        if c == '/' && chars.get(index + 1) == Some(&'*') {
            let close = (index + 2..chars.len().saturating_sub(1))
                .find(|&at| chars[at] == '*' && chars[at + 1] == '/');
            match close {
                Some(close) => {
                    index = close + 2;
                    continue;
                }
                None => {
                    scan.in_comment = true;
                    return scan;
                }
            }
        }
        if starts_regex(chars, index, previous)
            && let Some(end) = regex_end(chars, index)
        {
            index = end;
            previous = Some('"');
            continue;
        }
        match c {
            '(' | '[' | '{' => scan.stack.push((c, index)),
            ')' | ']' | '}' => {
                scan.stack.pop();
            }
            ';' if scan.stack.is_empty() => {
                note_use(&chars[scan.statement_start..index], &mut scan.used_database);
                scan.statement_start = index + 1;
                previous = None;
                index += 1;
                continue;
            }
            '\n' if scan.stack.is_empty() => {
                let next = skip_space(chars, index + 1);
                if next < chars.len() && starts_statement(chars, next) {
                    note_use(&chars[scan.statement_start..index], &mut scan.used_database);
                    scan.statement_start = next;
                    previous = None;
                    index = next;
                    continue;
                }
            }
            _ => {}
        }
        if !c.is_whitespace() {
            previous = Some(c);
        }
        index += 1;
    }
    scan
}

fn closing_bracket(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = open;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' || c == '\'' || c == '`' {
            index = quote_end(chars, index)?;
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

fn string_argument(chars: &[char]) -> Option<String> {
    let text: String = chars.iter().collect();
    let text = text.trim();
    let quote = text.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let inner = text.strip_prefix(quote)?.strip_suffix(quote)?;
    Some(inner.to_string())
}

fn statement_target(chars: &[char]) -> Target {
    let mut target = Target::default();
    let mut parts: Vec<String> = Vec::new();
    let mut index = skip_space(chars, 0);
    if chars.get(index..index + 2) != Some(&['d', 'b']) {
        return target;
    }
    index += 2;
    loop {
        index = skip_space(chars, index);
        match chars.get(index) {
            Some('.') => {
                index = skip_space(chars, index + 1);
                let start = index;
                while index < chars.len() && is_name_char(chars[index]) {
                    index += 1;
                }
                if start == index {
                    break;
                }
                let name: String = chars[start..index].iter().collect();
                let after = skip_space(chars, index);
                if chars.get(after) != Some(&'(') {
                    parts.push(name);
                    continue;
                }
                let Some(close) = closing_bracket(chars, after) else {
                    break;
                };
                let argument = string_argument(&chars[after + 1..close]);
                match name.as_str() {
                    "getSiblingDB" => target.database = argument,
                    "getCollection" => {
                        target.collection = argument;
                        break;
                    }
                    _ => break,
                }
                index = close + 1;
            }
            Some('[') => {
                if let Some(close) = closing_bracket(chars, index) {
                    target.collection = string_argument(&chars[index + 1..close]);
                }
                break;
            }
            _ => break,
        }
    }
    if target.collection.is_none() && !parts.is_empty() {
        target.collection = Some(parts.join("."));
    }
    target
}

fn name_before(chars: &[char], end: usize) -> String {
    let mut stop = end;
    while stop > 0 && chars[stop - 1].is_whitespace() {
        stop -= 1;
    }
    let mut start = stop;
    while start > 0 && is_name_char(chars[start - 1]) {
        start -= 1;
    }
    chars[start..stop].iter().collect()
}

fn opening_of_last_call(chars: &[char]) -> Option<usize> {
    let mut stack = Vec::new();
    let mut last = None;
    let mut index = 0;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' || c == '\'' || c == '`' {
            index = quote_end(chars, index)?;
            continue;
        }
        match c {
            '(' | '[' | '{' => stack.push(index),
            ')' | ']' | '}' => {
                let open = stack.pop()?;
                if stack.is_empty() {
                    last = Some(open);
                }
            }
            _ => {}
        }
        index += 1;
    }
    last
}

fn classify_receiver(receiver: &[char]) -> Suggest {
    let text: String = receiver.iter().collect();
    let text = text.trim();
    if text == "db" {
        return Suggest::DatabaseMembers { database: None };
    }
    if !text.starts_with("db") {
        return Suggest::Nothing;
    }
    if text.ends_with(')') {
        let Some(open) = opening_of_last_call(receiver) else {
            return Suggest::Nothing;
        };
        return match name_before(receiver, open).as_str() {
            "getSiblingDB" => Suggest::DatabaseMembers {
                database: statement_target(receiver).database,
            },
            "getCollection" => Suggest::CollectionMethods,
            "find" | "sort" | "limit" | "skip" | "project" | "projection" | "aggregate" => {
                Suggest::CursorMethods
            }
            _ => Suggest::Nothing,
        };
    }
    Suggest::CollectionMethods
}

fn argument_index(chars: &[char], open: usize, end: usize) -> usize {
    let mut depth = 0usize;
    let mut commas = 0;
    let mut index = open + 1;
    while index < end.min(chars.len()) {
        let c = chars[index];
        if c == '"' || c == '\'' || c == '`' {
            match quote_end(chars, index) {
                Some(next) => {
                    index = next;
                    continue;
                }
                None => break,
            }
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => commas += 1,
            _ => {}
        }
        index += 1;
    }
    commas
}

fn operators_for(method: &str, argument: usize, stack: &[(char, usize)]) -> Operators {
    let braces = stack.iter().filter(|(bracket, _)| *bracket == '{').count();
    match method {
        "aggregate" => {
            let shape: String = stack.iter().map(|(bracket, _)| *bracket).collect();
            if shape == "([{" || shape == "({" {
                Operators::Stage
            } else {
                Operators::Expression
            }
        }
        "updateOne" | "updateMany" => match (argument, braces) {
            (0, _) => Operators::Query,
            (1, 1) => Operators::Update,
            _ => Operators::None,
        },
        "find" | "findOne" | "replaceOne" if argument == 0 => Operators::Query,
        "countDocuments" | "count" | "deleteOne" | "deleteMany" => Operators::Query,
        "distinct" if argument == 1 => Operators::Query,
        _ => Operators::None,
    }
}

pub fn analyze(before: &str) -> Analysis {
    let chars: Vec<char> = before.chars().collect();
    let scan = scan(&chars);
    let used_database = scan.used_database.clone();
    let result = |suggest: Suggest, prefix: String| Analysis {
        suggest,
        prefix,
        used_database: used_database.clone(),
    };
    if scan.in_comment {
        return result(Suggest::Nothing, String::new());
    }
    let statement = &chars[scan.statement_start..];
    let stack: Vec<(char, usize)> = scan
        .stack
        .iter()
        .map(|(bracket, at)| (*bracket, at - scan.statement_start))
        .collect();
    let target = statement_target(statement);

    if let Some(start) = scan.string {
        let start = start - scan.statement_start;
        let content: String = statement[start..].iter().collect();
        let head: String = statement[..start - 1].iter().collect();
        let head = head.trim_end();
        let suggest = if head.ends_with("getSiblingDB(") {
            Suggest::Databases
        } else if head.ends_with("getCollection(") || head.ends_with('[') && stack.len() == 1 {
            Suggest::Collections {
                database: target.database,
            }
        } else if !stack.is_empty()
            && target.collection.is_some()
            && (content.starts_with('$') || matches!(head.chars().last(), Some('{' | ',' | '(')))
        {
            Suggest::FieldText {
                database: target.database,
                collection: target.collection,
                reference: content.starts_with('$'),
            }
        } else {
            Suggest::Nothing
        };
        return result(suggest, content);
    }

    let prefix_len = statement
        .iter()
        .rev()
        .take_while(|c| is_name_char(**c))
        .count();
    let head = &statement[..statement.len() - prefix_len];
    let prefix: String = statement[statement.len() - prefix_len..].iter().collect();
    let head_text: String = head.iter().collect();
    let trimmed = head_text.trim_end();
    let last = trimmed.chars().last();

    if stack.is_empty() {
        let ends_with_space = head_text.len() > trimmed.len();
        if trimmed.trim_start().is_empty() {
            return result(Suggest::Statement, prefix);
        }
        if trimmed.trim_start() == "use" && ends_with_space {
            return result(Suggest::Databases, prefix);
        }
        if trimmed.trim_start() == "show" && ends_with_space {
            return result(Suggest::ShowTargets, prefix);
        }
        let last_line = head_text.rsplit('\n').next().unwrap_or_default();
        if head_text.contains('\n') && last_line.trim().is_empty() && !prefix.is_empty() {
            return result(Suggest::Statement, prefix);
        }
    }

    if last == Some('.') {
        let receiver = &head[..trimmed.chars().count() - 1];
        let inside_call = !stack.is_empty();
        let suggest = if inside_call {
            Suggest::Nothing
        } else {
            classify_receiver(receiver)
        };
        return result(suggest, prefix);
    }

    let Some((innermost, _)) = stack.last().copied() else {
        return result(Suggest::Nothing, prefix);
    };
    let (method, argument) = match stack.first() {
        Some(('(', open)) => {
            let end = stack.get(1).map_or(head.len(), |(_, at)| *at);
            (name_before(statement, *open), argument_index(statement, *open, end))
        }
        _ => (String::new(), 0),
    };
    let suggest = match (innermost, last) {
        ('{', Some('{') | Some(',')) => Suggest::Keys {
            database: target.database,
            collection: target.collection,
            operators: operators_for(&method, argument, &stack),
        },
        ('{', Some(':')) => Suggest::Values,
        ('(' | '[', Some('(') | Some('[') | Some(',')) => Suggest::Values,
        _ => Suggest::Nothing,
    };
    result(suggest, prefix)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Candidate {
    label: String,
    detail: Option<String>,
    insert: String,
    kind: CompletionItemKind,
}

impl Candidate {
    fn new(label: impl Into<String>, insert: impl Into<String>, kind: CompletionItemKind) -> Self {
        Self {
            label: label.into(),
            detail: None,
            insert: insert.into(),
            kind,
        }
    }

    fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }
}

fn method_candidates(methods: &[(&str, &str)]) -> Vec<Candidate> {
    methods
        .iter()
        .map(|(name, signature)| {
            let insert = if signature.ends_with("()") {
                format!("{name}()")
            } else {
                format!("{name}(")
            };
            let parameters = signature.strip_prefix(name).unwrap_or(signature);
            Candidate::new(*name, insert, CompletionItemKind::METHOD).detail(parameters)
        })
        .collect()
}

fn operator_candidates(operators: Operators) -> Vec<Candidate> {
    operators
        .names()
        .iter()
        .map(|name| Candidate::new(*name, *name, CompletionItemKind::OPERATOR))
        .collect()
}

fn field_candidates(fields: &[String], quoted: bool, reference: bool) -> Vec<Candidate> {
    fields
        .iter()
        .map(|field| {
            let label = if reference {
                format!("${field}")
            } else {
                field.clone()
            };
            let insert = if quoted || is_simple_name(field) {
                label.clone()
            } else {
                format!("\"{field}\"")
            };
            Candidate::new(label, insert, CompletionItemKind::FIELD)
        })
        .collect()
}

fn without_complete_word(candidates: Vec<Candidate>, prefix: &str) -> Vec<Candidate> {
    if candidates.iter().any(|candidate| candidate.insert == prefix) {
        Vec::new()
    } else {
        candidates
    }
}

fn ranked(candidates: Vec<Candidate>, typed: &str) -> Vec<Candidate> {
    let prefix = typed.to_lowercase();
    let mut matches: Vec<(u8, Candidate)> = candidates
        .into_iter()
        .filter_map(|candidate| {
            let label = candidate.label.to_lowercase();
            let rank = if label.starts_with(&prefix) {
                0
            } else if label.contains(&prefix) {
                1
            } else {
                return None;
            };
            Some((rank, candidate))
        })
        .collect();
    matches.sort_by_key(|(rank, _)| *rank);
    if let [(_, only)] = matches.as_slice()
        && only.insert == typed
    {
        return Vec::new();
    }
    matches
        .into_iter()
        .map(|(_, candidate)| candidate)
        .take(MAX_ITEMS)
        .collect()
}

fn response(candidates: Vec<Candidate>, prefix: &str, text: &Rope, offset: usize) -> CompletionResponse {
    let start = offset.saturating_sub(prefix.len());
    let range = lsp_types::Range {
        start: text.offset_to_position(start),
        end: text.offset_to_position(offset),
    };
    let items = ranked(candidates, prefix)
        .into_iter()
        .map(|candidate| CompletionItem {
            label: candidate.label,
            detail: candidate.detail,
            kind: Some(candidate.kind),
            filter_text: Some(prefix.to_string()),
            text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                range,
                new_text: candidate.insert,
            })),
            ..CompletionItem::default()
        })
        .collect();
    CompletionResponse::Array(items)
}

pub fn highlight_match(query: &str, item: &CompletionItem) -> Vec<Range<usize>> {
    highlight_contains(item.filter_text.as_deref().unwrap_or(query), item)
}

type FieldLoad = Shared<Task<Arc<Vec<String>>>>;

enum Source {
    Shell { database: Entity<InputState> },
    Pipeline { namespace: Entity<InputState> },
}

pub struct MongoCompletion {
    app: Entity<AppState>,
    conn_id: String,
    source: Source,
    pending: Rc<RefCell<HashMap<String, FieldLoad>>>,
}

pub fn pipeline_context(collection: &str, typed: &str) -> String {
    format!(
        "db.getCollection({}).aggregate({typed}",
        serde_json::to_string(collection).unwrap_or_default()
    )
}

impl MongoCompletion {
    pub fn new(app: Entity<AppState>, conn_id: String, database: Entity<InputState>) -> Self {
        Self {
            app,
            conn_id,
            source: Source::Shell { database },
            pending: Rc::default(),
        }
    }

    pub fn for_pipeline(app: Entity<AppState>, conn_id: String, namespace: Entity<InputState>) -> Self {
        Self {
            app,
            conn_id,
            source: Source::Pipeline { namespace },
            pending: Rc::default(),
        }
    }

    fn context(&self, typed: String, cx: &App) -> (String, String) {
        match &self.source {
            Source::Shell { database } => (typed, database.read(cx).value().trim().to_string()),
            Source::Pipeline { namespace } => {
                let namespace = namespace.read(cx).value();
                let (database, collection) = namespace.trim().split_once('.').unwrap_or_default();
                (pipeline_context(collection, &typed), database.to_string())
            }
        }
    }

    fn load_fields(
        &self,
        session: Arc<Session>,
        key: String,
        database: String,
        collection: String,
        cx: &mut App,
    ) -> FieldLoad {
        let app = self.app.clone();
        let conn_id = self.conn_id.clone();
        let pending = self.pending.clone();
        cx.spawn(async move |cx| {
            let loaded = run_db({
                let (database, collection) = (database.clone(), collection.clone());
                async move { session.as_mongo()?.sample_fields(&database, &collection).await }
            })
            .await;
            pending.borrow_mut().remove(&key);
            let Ok(fields) = loaded else {
                return Arc::default();
            };
            app.update(cx, |app, _| {
                app.set_fields(&conn_id, &database, &collection, fields.clone())
            });
            Arc::new(fields)
        })
        .shared()
    }

    fn database_names(&self, cx: &App) -> Vec<Candidate> {
        self.app
            .read(cx)
            .namespaces(&self.conn_id)
            .iter()
            .map(|namespace| {
                Candidate::new(&namespace.name, &namespace.name, CompletionItemKind::MODULE)
                    .detail("database")
            })
            .collect()
    }

    fn collection_names(&self, database: &str, quoted: bool, cx: &mut App) -> Vec<Candidate> {
        let known = self
            .app
            .read(cx)
            .namespaces(&self.conn_id)
            .iter()
            .find(|namespace| namespace.name == database)
            .map(|namespace| namespace.objects.clone());
        let objects = match known {
            Some(Some(objects)) => objects,
            Some(None) => {
                let conn_id = self.conn_id.clone();
                let database = database.to_string();
                self.app
                    .update(cx, |app, cx| app.load_objects(&conn_id, &database, false, cx));
                Vec::new()
            }
            None => Vec::new(),
        };
        objects
            .into_iter()
            .map(|object| {
                let insert = if quoted || is_simple_name(&object.name) {
                    object.name.clone()
                } else {
                    format!("getCollection(\"{}\")", object.name)
                };
                Candidate::new(object.name, insert, CompletionItemKind::CLASS).detail("collection")
            })
            .collect()
    }
}

impl CompletionProvider for MongoCompletion {
    fn completions(
        &self,
        text: &Rope,
        offset: usize,
        trigger: CompletionContext,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<CompletionResponse>> {
        let (before, default_database) = self.context(text.slice(0..offset).to_string(), cx);
        let analysis = analyze(&before);
        let invoked = trigger.trigger_kind == CompletionTriggerKind::INVOKED;
        let prefix = analysis.prefix.clone();
        let current_database = analysis.used_database.clone().unwrap_or(default_database);
        let database_of = |database: &Option<String>| database.clone().unwrap_or(current_database.clone());
        let needs_prefix = |candidates: Vec<Candidate>| {
            if prefix.is_empty() && !invoked {
                Vec::new()
            } else {
                candidates
            }
        };

        let mut field_request: Option<(String, String, bool, bool)> = None;
        let candidates = match &analysis.suggest {
            Suggest::Nothing => Vec::new(),
            Suggest::Statement => needs_prefix(vec![
                Candidate::new("db", "db", CompletionItemKind::KEYWORD).detail("database"),
                Candidate::new("use", "use ", CompletionItemKind::KEYWORD).detail("use <database>"),
                Candidate::new("show", "show ", CompletionItemKind::KEYWORD)
                    .detail("show dbs | collections"),
            ]),
            Suggest::Databases => self.database_names(cx),
            Suggest::ShowTargets => vec![
                Candidate::new("dbs", "dbs", CompletionItemKind::KEYWORD),
                Candidate::new("collections", "collections", CompletionItemKind::KEYWORD),
            ],
            Suggest::DatabaseMembers { database } => {
                let mut candidates = self.collection_names(&database_of(database), false, cx);
                candidates.extend(method_candidates(DATABASE_METHODS));
                candidates
            }
            Suggest::Collections { database } => self.collection_names(&database_of(database), true, cx),
            Suggest::CollectionMethods => method_candidates(COLLECTION_METHODS),
            Suggest::CursorMethods => {
                let mut candidates = method_candidates(CURSOR_METHODS);
                candidates.push(
                    Candidate::new("toArray", "toArray()", CompletionItemKind::METHOD)
                        .detail("toArray()"),
                );
                candidates
            }
            Suggest::Keys {
                database,
                collection,
                operators,
            } => {
                if let Some(collection) = collection.clone().filter(|_| operators.allows_fields())
                    && !prefix.starts_with('$')
                {
                    field_request = Some((database_of(database), collection, false, false));
                }
                operator_candidates(*operators)
            }
            Suggest::FieldText {
                database,
                collection,
                reference,
            } => {
                if let Some(collection) = collection.clone() {
                    field_request = Some((database_of(database), collection, true, *reference));
                }
                Vec::new()
            }
            Suggest::Values => needs_prefix(
                VALUE_HELPERS
                    .iter()
                    .map(|(label, insert)| Candidate::new(*label, *insert, CompletionItemKind::FUNCTION))
                    .collect(),
            ),
        };
        let candidates = match &analysis.suggest {
            Suggest::Statement | Suggest::Databases | Suggest::ShowTargets => {
                without_complete_word(candidates, &prefix)
            }
            _ => candidates,
        };

        let Some((database, collection, quoted, reference)) = field_request
            .filter(|(database, collection, _, _)| !database.is_empty() && !collection.is_empty())
        else {
            return Task::ready(Ok(response(candidates, &prefix, text, offset)));
        };
        let with_fields = move |fields: &[String], mut candidates: Vec<Candidate>| {
            let mut all = field_candidates(fields, quoted, reference);
            all.append(&mut candidates);
            all
        };
        if let Some(fields) = self.app.read(cx).fields(&self.conn_id, &database, &collection) {
            return Task::ready(Ok(response(with_fields(&fields, candidates), &prefix, text, offset)));
        }
        let key = format!("{database}.{collection}");
        let running = self.pending.borrow().get(&key).cloned();
        let load = match running {
            Some(load) => load,
            None => {
                let Some(session) = self.app.read(cx).session(&self.conn_id) else {
                    return Task::ready(Ok(response(candidates, &prefix, text, offset)));
                };
                let load = self.load_fields(session, key.clone(), database, collection, cx);
                self.pending.borrow_mut().insert(key, load.clone());
                load
            }
        };
        let text = text.clone();
        cx.spawn(async move |_| {
            let fields = load.await;
            Ok(response(with_fields(&fields, candidates), &prefix, &text, offset))
        })
    }

    fn is_completion_trigger(&self, _: usize, new_text: &str, _: &mut App) -> bool {
        !new_text.is_empty()
            && !new_text.contains('\n')
            && new_text.chars().count() <= MAX_TRIGGER_CHARS
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggest(before: &str) -> Suggest {
        analyze(before).suggest
    }

    fn keys(collection: &str, operators: Operators) -> Suggest {
        Suggest::Keys {
            database: None,
            collection: Some(collection.into()),
            operators,
        }
    }

    #[test]
    fn suggests_statement_words_and_databases() {
        assert_eq!(analyze("d"), Analysis { suggest: Suggest::Statement, prefix: "d".into(), used_database: None });
        assert_eq!(suggest(""), Suggest::Statement);
        assert_eq!(suggest("use "), Suggest::Databases);
        assert_eq!(analyze("use sh").prefix, "sh");
        assert_eq!(suggest("show c"), Suggest::ShowTargets);
        assert_eq!(suggest("db.orders.find()\nu"), Suggest::Statement);
        assert_eq!(suggest("db.getSiblingDB(\"sh"), Suggest::Databases);
    }

    #[test]
    fn suggests_collections_and_methods_after_a_period() {
        assert_eq!(suggest("db."), Suggest::DatabaseMembers { database: None });
        assert_eq!(analyze("db.ord").prefix, "ord");
        assert_eq!(
            suggest("db.getSiblingDB(\"shop\")."),
            Suggest::DatabaseMembers { database: Some("shop".into()) }
        );
        assert_eq!(suggest("db.orders."), Suggest::CollectionMethods);
        assert_eq!(suggest("db.orders.fi"), Suggest::CollectionMethods);
        assert_eq!(suggest("db.getCollection(\"my-orders\")."), Suggest::CollectionMethods);
        assert_eq!(suggest("db[\"my-orders\"]."), Suggest::CollectionMethods);
        assert_eq!(suggest("db.orders.find({ a: 1 })."), Suggest::CursorMethods);
        assert_eq!(suggest("db.orders.find({ a: 1 })\n  .sort({ a: 1 }).li"), Suggest::CursorMethods);
        assert_eq!(suggest("db.orders.drop()."), Suggest::Nothing);
        assert_eq!(suggest("db.getCollection(\"or"), Suggest::Collections { database: None });
        assert_eq!(suggest("db[\"or"), Suggest::Collections { database: None });
    }

    #[test]
    fn suggests_fields_and_query_operators_in_a_filter() {
        assert_eq!(suggest("db.orders.find({"), keys("orders", Operators::Query));
        assert_eq!(suggest("db.orders.find({ status: \"PAID\", to"), keys("orders", Operators::Query));
        assert_eq!(suggest("db.orders.find({ total: { $g"), keys("orders", Operators::Query));
        assert_eq!(analyze("db.orders.find({ total: { $g").prefix, "$g");
        assert_eq!(suggest("db.orders.find({}, { "), keys("orders", Operators::None));
        assert_eq!(suggest("db.orders.find({}).sort({ "), keys("orders", Operators::None));
        assert_eq!(suggest("db.system.profile.countDocuments({ "), keys("system.profile", Operators::Query));
        assert_eq!(
            suggest("db.getSiblingDB(\"shop\").orders.deleteMany({ "),
            Suggest::Keys {
                database: Some("shop".into()),
                collection: Some("orders".into()),
                operators: Operators::Query,
            }
        );
    }

    #[test]
    fn suggests_update_and_stage_operators() {
        assert_eq!(suggest("db.orders.updateMany({ a: 1 }, { "), keys("orders", Operators::Update));
        assert_eq!(suggest("db.orders.updateMany({ a: 1 }, { $set: { "), keys("orders", Operators::None));
        assert_eq!(suggest("db.orders.updateOne({ "), keys("orders", Operators::Query));
        assert_eq!(suggest("db.orders.aggregate([{ "), keys("orders", Operators::Stage));
        assert_eq!(suggest("db.orders.aggregate([{ $match: { a: 1 } }, { $"), keys("orders", Operators::Stage));
        let in_pipeline = |typed: &str| analyze(&pipeline_context("my-orders", typed));
        assert_eq!(in_pipeline("[\n  { $ma").suggest, keys("my-orders", Operators::Stage));
        assert_eq!(in_pipeline("[\n  { $ma").prefix, "$ma");
        assert_eq!(in_pipeline("{ ").suggest, keys("my-orders", Operators::Stage));
        assert_eq!(
            in_pipeline("[\n  { $match: { status: 1 } },\n  { $group: { ").suggest,
            keys("my-orders", Operators::Expression)
        );
        assert_eq!(
            in_pipeline("[ { $group: { _id: \"$cus").suggest,
            Suggest::FieldText {
                database: None,
                collection: Some("my-orders".into()),
                reference: true,
            }
        );
        assert_eq!(suggest("db.orders.aggregate([{ $group: { _id: \"$status\", n: { "), keys("orders", Operators::Expression));
    }

    #[test]
    fn suggests_field_names_in_a_string() {
        let field_text = |reference| Suggest::FieldText {
            database: None,
            collection: Some("orders".into()),
            reference,
        };
        assert_eq!(suggest("db.orders.distinct(\"sta"), field_text(false));
        assert_eq!(suggest("db.orders.find({ \"customer.na"), field_text(false));
        assert_eq!(analyze("db.orders.find({ \"customer.na").prefix, "customer.na");
        assert_eq!(suggest("db.orders.aggregate([{ $group: { _id: \"$sta"), field_text(true));
    }

    #[test]
    fn suggests_values_and_nothing_in_other_positions() {
        assert_eq!(suggest("db.orders.find({ _id: Obj"), Suggest::Values);
        assert_eq!(suggest("db.orders.find({ tags: { $in: [ tr"), Suggest::Values);
        assert_eq!(suggest("db.orders.find({ status "), Suggest::Nothing);
        assert_eq!(suggest("db.orders.find({}) // db."), Suggest::Nothing);
        assert_eq!(suggest("/* db."), Suggest::Nothing);
        assert_eq!(suggest("db.orders.find({ note: /a.b/ }, { "), keys("orders", Operators::None));
    }

    #[test]
    fn keeps_the_database_of_an_earlier_use_statement() {
        let analysis = analyze("use shop;\ndb.orders.find({ ");
        assert_eq!(analysis.used_database.as_deref(), Some("shop"));
        assert_eq!(analysis.suggest, keys("orders", Operators::Query));
        let analysis = analyze("use shop\ndb.orders.find({});\nuse other\ndb.");
        assert_eq!(analysis.used_database.as_deref(), Some("other"));
        assert_eq!(analysis.suggest, Suggest::DatabaseMembers { database: None });
    }

    #[test]
    fn ranks_and_quotes_the_candidates() {
        let fields = vec!["status".to_string(), "customer.name".to_string(), "total".to_string()];
        let unquoted = field_candidates(&fields, false, false);
        assert_eq!(unquoted[1].insert, "\"customer.name\"");
        assert_eq!(unquoted[0].insert, "status");
        let reference = field_candidates(&fields, true, true);
        assert_eq!(reference[1].label, "$customer.name");
        assert_eq!(reference[1].insert, "$customer.name");
        let labels: Vec<String> = ranked(unquoted, "t")
            .into_iter()
            .map(|candidate| candidate.label)
            .collect();
        assert_eq!(labels, ["total", "status", "customer.name"]);
        let methods = method_candidates(COLLECTION_METHODS);
        let find = methods.iter().find(|method| method.label == "find").unwrap();
        assert_eq!(find.insert, "find(");
        let indexes = methods.iter().find(|method| method.label == "getIndexes").unwrap();
        assert_eq!(indexes.insert, "getIndexes()");
        assert!(ranked(operator_candidates(Operators::Query), "$gt").len() == 2);
        assert!(ranked(operator_candidates(Operators::Query), "$gte").is_empty());
        assert_eq!(find.detail.as_deref(), Some("(filter, projection)"));
    }

    #[test]
    fn hides_the_menu_for_a_complete_word() {
        let names = |names: &[&str]| -> Vec<Candidate> {
            names
                .iter()
                .map(|name| Candidate::new(*name, *name, CompletionItemKind::MODULE))
                .collect()
        };
        assert!(without_complete_word(names(&["shop", "shop_test"]), "shop").is_empty());
        assert_eq!(without_complete_word(names(&["shop", "shop_test"]), "sho").len(), 2);
        assert!(ranked(names(&["admin", "shop"]), "admin").is_empty());
        assert_eq!(ranked(names(&["admin", "shop"]), "adm").len(), 1);
    }
}
