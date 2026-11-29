use std::collections::VecDeque;

use mongodb::bson::{Bson, Document};

use super::shell_json::{parse_value, regex_end, shell_text, starts_regex};

#[derive(Clone, Debug, PartialEq)]
pub enum Statement {
    Use(String),
    ShowDatabases,
    ShowCollections,
    Command(ShellCommand),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellCommand {
    pub database: Option<String>,
    pub collection: Option<String>,
    pub op: Op,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FindSpec {
    pub filter: Document,
    pub projection: Option<Document>,
    pub sort: Option<Document>,
    pub skip: Option<u64>,
    pub limit: Option<i64>,
    pub count: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateSpec {
    Document(Document),
    Pipeline(Vec<Document>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum IndexTarget {
    Name(String),
    Keys(Document),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    Find(FindSpec),
    FindOne {
        filter: Document,
        projection: Option<Document>,
    },
    Count {
        filter: Document,
    },
    EstimatedCount,
    Distinct {
        field: String,
        filter: Document,
    },
    Aggregate {
        pipeline: Vec<Document>,
    },
    InsertOne(Document),
    InsertMany(Vec<Document>),
    Update {
        filter: Document,
        update: UpdateSpec,
        many: bool,
        upsert: bool,
    },
    Replace {
        filter: Document,
        replacement: Document,
        upsert: bool,
    },
    Delete {
        filter: Document,
        many: bool,
    },
    GetIndexes,
    CreateIndex {
        keys: Document,
        options: Document,
    },
    DropIndex(IndexTarget),
    Drop,
    Stats,
    CollectionNames,
    CreateCollection {
        name: String,
        options: Document,
    },
    RunCommand(Document),
    DatabaseStats,
}

impl Statement {
    pub fn pageable_find(&self) -> Option<&FindSpec> {
        match self {
            Statement::Command(ShellCommand {
                op: Op::Find(spec), ..
            }) if spec.limit.is_none() && !spec.count => Some(spec),
            _ => None,
        }
    }

    pub fn editable_find(&self) -> Option<(Option<&str>, &str)> {
        match self {
            Statement::Command(ShellCommand {
                database,
                collection: Some(collection),
                op:
                    Op::Find(FindSpec {
                        projection: None,
                        count: false,
                        ..
                    })
                    | Op::FindOne {
                        projection: None, ..
                    },
            }) => Some((database.as_deref(), collection)),
            _ => None,
        }
    }

    pub fn changes_schema(&self) -> bool {
        matches!(
            self,
            Statement::Command(ShellCommand {
                op: Op::Drop
                    | Op::CreateCollection { .. }
                    | Op::RunCommand(_)
                    | Op::InsertOne(_)
                    | Op::InsertMany(_)
                    | Op::Update { upsert: true, .. }
                    | Op::Replace { upsert: true, .. },
                ..
            })
        )
    }

    pub fn target(&self) -> Option<(Option<&str>, &str)> {
        match self {
            Statement::Command(command) => command
                .collection
                .as_deref()
                .map(|collection| (command.database.as_deref(), collection)),
            _ => None,
        }
    }
}

const INVALID_DATABASE_CHARS: &str = "/\\.\"$*<>:|?()";

pub const COLLECTION_METHODS: &[(&str, &str)] = &[
    ("find", "find(filter, projection)"),
    ("findOne", "findOne(filter, projection)"),
    ("countDocuments", "countDocuments(filter)"),
    ("estimatedDocumentCount", "estimatedDocumentCount()"),
    ("distinct", "distinct(field, filter)"),
    ("aggregate", "aggregate([stage, …])"),
    ("insertOne", "insertOne(document)"),
    ("insertMany", "insertMany([document, …])"),
    ("updateOne", "updateOne(filter, update, { upsert })"),
    ("updateMany", "updateMany(filter, update, { upsert })"),
    ("replaceOne", "replaceOne(filter, document, { upsert })"),
    ("deleteOne", "deleteOne(filter)"),
    ("deleteMany", "deleteMany(filter)"),
    ("getIndexes", "getIndexes()"),
    ("createIndex", "createIndex(keys, options)"),
    ("dropIndex", "dropIndex(name)"),
    ("stats", "stats()"),
    ("drop", "drop()"),
];

pub const DATABASE_METHODS: &[(&str, &str)] = &[
    ("getCollection", "getCollection(name)"),
    ("getSiblingDB", "getSiblingDB(name)"),
    ("getCollectionNames", "getCollectionNames()"),
    ("createCollection", "createCollection(name, options)"),
    ("runCommand", "runCommand(command)"),
    ("stats", "stats()"),
];

pub const CURSOR_METHODS: &[(&str, &str)] = &[
    ("sort", "sort({ field: 1 })"),
    ("limit", "limit(number)"),
    ("skip", "skip(number)"),
    ("project", "project({ field: 1 })"),
    ("count", "count()"),
];

struct Segment {
    name: String,
    arguments: Option<Vec<String>>,
}

fn string_end(chars: &[char], start: usize) -> Option<usize> {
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

fn skip_token(chars: &[char], index: usize, previous: Option<char>) -> Option<usize> {
    let c = chars[index];
    if c == '"' || c == '\'' || c == '`' {
        return Some(string_end(chars, index).unwrap_or(chars.len()));
    }
    if c == '/' && chars.get(index + 1) == Some(&'/') {
        let end = chars[index..]
            .iter()
            .position(|&c| c == '\n')
            .map_or(chars.len(), |offset| index + offset);
        return Some(end);
    }
    if c == '/' && chars.get(index + 1) == Some(&'*') {
        let mut end = index + 2;
        while end < chars.len() && !(chars[end] == '*' && chars.get(end + 1) == Some(&'/')) {
            end += 1;
        }
        return Some((end + 2).min(chars.len()));
    }
    if starts_regex(chars, index, previous) {
        return regex_end(chars, index);
    }
    None
}

fn is_comment(chars: &[char], index: usize) -> bool {
    chars[index] == '/' && matches!(chars.get(index + 1), Some('/') | Some('*'))
}

pub fn starts_statement(chars: &[char], index: usize) -> bool {
    let rest: String = chars[index..].iter().take(5).collect();
    rest.starts_with("db.") || rest.starts_with("db[") || rest.starts_with("use ") || rest.starts_with("show ")
}

fn split_spans(text: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut start: Option<usize> = None;
    let mut depth = 0usize;
    let mut previous: Option<char> = None;
    let mut index = 0;
    let mut flush = |current: &mut String, start: &mut Option<usize>| {
        let statement = current.trim();
        if let Some(start) = start.take().filter(|_| !statement.is_empty()) {
            statements.push((start, statement.to_string()));
        }
        current.clear();
    };
    while index < chars.len() {
        let c = chars[index];
        if let Some(end) = skip_token(&chars, index, previous) {
            if is_comment(&chars, index) {
                current.push(' ');
            } else {
                start.get_or_insert(index);
                current.extend(&chars[index..end]);
                previous = Some('"');
            }
            index = end;
            continue;
        }
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && c == ';' {
            flush(&mut current, &mut start);
            previous = None;
            index += 1;
            continue;
        }
        if depth == 0 && c == '\n' {
            let mut next = index + 1;
            while next < chars.len() && chars[next].is_whitespace() {
                next += 1;
            }
            if next < chars.len() && starts_statement(&chars, next) {
                flush(&mut current, &mut start);
                previous = None;
                index = next;
                continue;
            }
        }
        current.push(c);
        if !c.is_whitespace() {
            start.get_or_insert(index);
            previous = Some(c);
        }
        index += 1;
    }
    flush(&mut current, &mut start);
    statements
}

pub fn split_statements(text: &str) -> Vec<String> {
    split_spans(text)
        .into_iter()
        .map(|(_, statement)| statement)
        .collect()
}

pub fn statements_at(text: &str, cursor: usize) -> (Vec<String>, usize) {
    let position = text
        .char_indices()
        .take_while(|(offset, _)| *offset < cursor)
        .count();
    let spans = split_spans(text);
    let index = spans
        .iter()
        .rposition(|(start, _)| *start <= position)
        .unwrap_or(0);
    let statements = spans.into_iter().map(|(_, statement)| statement).collect();
    (statements, index)
}

pub fn statement_at(text: &str, cursor: usize) -> Option<String> {
    let (mut statements, index) = statements_at(text, cursor);
    (index < statements.len()).then(|| statements.swap_remove(index))
}

fn matching_close(chars: &[char], open: usize) -> Result<usize, String> {
    let mut depth = 0usize;
    let mut previous: Option<char> = None;
    let mut index = open;
    while index < chars.len() {
        if let Some(end) = skip_token(chars, index, previous) {
            index = end;
            previous = Some('"');
            continue;
        }
        let c = chars[index];
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(index);
                }
            }
            _ => {}
        }
        if !c.is_whitespace() {
            previous = Some(c);
        }
        index += 1;
    }
    Err("A bracket is not closed.".into())
}

fn split_arguments(chars: &[char]) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut previous: Option<char> = None;
    let mut index = 0;
    while index < chars.len() {
        if let Some(end) = skip_token(chars, index, previous) {
            if !is_comment(chars, index) {
                current.extend(&chars[index..end]);
                previous = Some('"');
            }
            index = end;
            continue;
        }
        let c = chars[index];
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth = depth.saturating_sub(1),
            _ => {}
        }
        if depth == 0 && c == ',' {
            arguments.push(current.trim().to_string());
            current.clear();
            previous = Some(',');
        } else {
            current.push(c);
            if !c.is_whitespace() {
                previous = Some(c);
            }
        }
        index += 1;
    }
    if !current.trim().is_empty() {
        arguments.push(current.trim().to_string());
    }
    arguments
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn parse_chain(text: &str) -> Result<VecDeque<Segment>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut segments = VecDeque::new();
    let mut index = 2;
    loop {
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        let Some(&c) = chars.get(index) else {
            break;
        };
        let name = match c {
            '.' => {
                index += 1;
                while index < chars.len() && chars[index].is_whitespace() {
                    index += 1;
                }
                let start = index;
                while index < chars.len() && is_name_char(chars[index]) {
                    index += 1;
                }
                if start == index {
                    return Err("A name must follow each period.".into());
                }
                chars[start..index].iter().collect::<String>()
            }
            '[' => {
                let close = matching_close(&chars, index)?;
                let inner: String = chars[index + 1..close].iter().collect();
                index = close + 1;
                match parse_value(&inner)? {
                    Bson::String(name) => name,
                    _ => return Err("Use a string in the brackets, for example db[\"orders\"].".into()),
                }
            }
            _ => {
                let rest: String = chars[index..].iter().take(24).collect();
                return Err(format!("The statement has text that is not expected: {rest}"));
            }
        };
        while index < chars.len() && chars[index].is_whitespace() {
            index += 1;
        }
        let arguments = if chars.get(index) == Some(&'(') {
            let close = matching_close(&chars, index)?;
            let arguments = split_arguments(&chars[index + 1..close]);
            index = close + 1;
            Some(arguments)
        } else {
            None
        };
        segments.push_back(Segment { name, arguments });
    }
    Ok(segments)
}

struct Arguments<'a> {
    method: &'a str,
    values: Vec<Bson>,
}

impl<'a> Arguments<'a> {
    fn parse(method: &'a str, texts: &[String]) -> Result<Self, String> {
        let values = texts
            .iter()
            .map(|text| parse_value(text).map_err(|error| format!("{method}: {error}")))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { method, values })
    }

    fn document(&self, index: usize) -> Result<Option<Document>, String> {
        match self.values.get(index) {
            None | Some(Bson::Null) => Ok(None),
            Some(Bson::Document(document)) => Ok(Some(document.clone())),
            Some(_) => Err(format!(
                "{}: argument {} must be a document.",
                self.method,
                index + 1
            )),
        }
    }

    fn required_document(&self, index: usize, what: &str) -> Result<Document, String> {
        self.document(index)?
            .ok_or_else(|| format!("{} needs {what}.", self.method))
    }

    fn string(&self, index: usize, what: &str) -> Result<String, String> {
        match self.values.get(index) {
            Some(Bson::String(text)) => Ok(text.clone()),
            _ => Err(format!("{} needs {what}.", self.method)),
        }
    }

    fn number(&self, index: usize) -> Result<i64, String> {
        match self.values.get(index) {
            Some(Bson::Int32(number)) => Ok(i64::from(*number)),
            Some(Bson::Int64(number)) => Ok(*number),
            Some(Bson::Double(number)) if number.fract() == 0.0 => Ok(*number as i64),
            _ => Err(format!("{} needs a whole number.", self.method)),
        }
    }

    fn documents(&self, index: usize, what: &str) -> Result<Vec<Document>, String> {
        let error = || format!("{} needs {what}.", self.method);
        match self.values.get(index) {
            Some(Bson::Array(items)) => items
                .iter()
                .map(|item| item.as_document().cloned().ok_or_else(error))
                .collect(),
            _ => Err(error()),
        }
    }

    fn flag(&self, index: usize, name: &str) -> Result<bool, String> {
        Ok(self
            .document(index)?
            .and_then(|options| options.get_bool(name).ok())
            .unwrap_or(false))
    }
}

fn collection_op(method: &str, arguments: &[String]) -> Result<Op, String> {
    let args = Arguments::parse(method, arguments)?;
    let filter_or_all = |index| args.document(index).map(Option::unwrap_or_default);
    let op = match method {
        "find" => Op::Find(FindSpec {
            filter: filter_or_all(0)?,
            projection: args.document(1)?,
            ..FindSpec::default()
        }),
        "findOne" => Op::FindOne {
            filter: filter_or_all(0)?,
            projection: args.document(1)?,
        },
        "countDocuments" | "count" => Op::Count {
            filter: filter_or_all(0)?,
        },
        "estimatedDocumentCount" => Op::EstimatedCount,
        "distinct" => Op::Distinct {
            field: args.string(0, "a field name")?,
            filter: filter_or_all(1)?,
        },
        "aggregate" => {
            let pipeline = match args.values.first() {
                None => Vec::new(),
                Some(Bson::Array(_)) => args.documents(0, "a list of stages")?,
                Some(_) => args
                    .values
                    .iter()
                    .map(|stage| {
                        stage
                            .as_document()
                            .cloned()
                            .ok_or_else(|| "aggregate needs a list of stages.".to_string())
                    })
                    .collect::<Result<_, _>>()?,
            };
            Op::Aggregate { pipeline }
        }
        "insertOne" => Op::InsertOne(args.required_document(0, "a document")?),
        "insertMany" => Op::InsertMany(args.documents(0, "a list of documents")?),
        "insert" => match args.values.first() {
            Some(Bson::Array(_)) => Op::InsertMany(args.documents(0, "a list of documents")?),
            _ => Op::InsertOne(args.required_document(0, "a document")?),
        },
        "updateOne" | "updateMany" => {
            let filter = args.required_document(0, "a filter. Use {} to match all documents")?;
            let update = match args.values.get(1) {
                Some(Bson::Document(update)) => UpdateSpec::Document(update.clone()),
                Some(Bson::Array(_)) => UpdateSpec::Pipeline(args.documents(1, "an update")?),
                _ => return Err(format!("{method} needs an update, for example {{ $set: {{ … }} }}.")),
            };
            Op::Update {
                filter,
                update,
                many: method == "updateMany",
                upsert: args.flag(2, "upsert")?,
            }
        }
        "replaceOne" => Op::Replace {
            filter: args.required_document(0, "a filter")?,
            replacement: args.required_document(1, "a replacement document")?,
            upsert: args.flag(2, "upsert")?,
        },
        "deleteOne" | "deleteMany" => Op::Delete {
            filter: args.required_document(0, "a filter. Use {} to match all documents")?,
            many: method == "deleteMany",
        },
        "getIndexes" | "indexes" => Op::GetIndexes,
        "createIndex" => Op::CreateIndex {
            keys: args.required_document(0, "the index keys, for example { status: 1 }")?,
            options: args.document(1)?.unwrap_or_default(),
        },
        "dropIndex" => match args.values.first() {
            Some(Bson::String(name)) => Op::DropIndex(IndexTarget::Name(name.clone())),
            Some(Bson::Document(keys)) => Op::DropIndex(IndexTarget::Keys(keys.clone())),
            _ => return Err("dropIndex needs an index name or the index keys.".into()),
        },
        "drop" => Op::Drop,
        "stats" => Op::Stats,
        _ => return Err(format!("The method {method}() is not supported.")),
    };
    Ok(op)
}

fn apply_modifier(spec: &mut FindSpec, name: &str, arguments: &[String]) -> Result<(), String> {
    let args = Arguments::parse(name, arguments)?;
    match name {
        "sort" => spec.sort = Some(args.required_document(0, "a document, for example { total: -1 }")?),
        "project" | "projection" => spec.projection = Some(args.required_document(0, "a document")?),
        "limit" => spec.limit = Some(args.number(0)?),
        "skip" => {
            spec.skip = Some(
                u64::try_from(args.number(0)?).map_err(|_| "skip needs a number that is not negative.".to_string())?,
            )
        }
        "count" | "itcount" | "size" => spec.count = true,
        "toArray" | "pretty" => {}
        _ => return Err(format!("The method {name}() is not supported after find().")),
    }
    Ok(())
}

fn parse_command(text: &str) -> Result<ShellCommand, String> {
    let mut segments = parse_chain(text)?;
    let mut database = None;
    let mut collection = None;
    if let Some(Segment {
        name,
        arguments: Some(arguments),
    }) = segments.front()
        && name == "getSiblingDB"
    {
        database = Some(Arguments::parse("getSiblingDB", arguments)?.string(0, "a database name")?);
        segments.pop_front();
    }
    let mut name_parts: Vec<String> = Vec::new();
    while segments.front().is_some_and(|segment| segment.arguments.is_none()) {
        name_parts.extend(segments.pop_front().map(|segment| segment.name));
    }
    if !name_parts.is_empty() {
        collection = Some(name_parts.join("."));
    } else {
        let Some(segment) = segments.front() else {
            return Err("Add a method, for example db.orders.find({}).".into());
        };
        let arguments = segment.arguments.clone().unwrap_or_default();
        let args = Arguments::parse(&segment.name, &arguments)?;
        let op = match segment.name.as_str() {
            "getCollection" => {
                collection = Some(args.string(0, "a collection name")?);
                None
            }
            "getCollectionNames" => Some(Op::CollectionNames),
            "createCollection" => Some(Op::CreateCollection {
                name: args.string(0, "a collection name")?,
                options: args.document(1)?.unwrap_or_default(),
            }),
            "runCommand" => Some(Op::RunCommand(args.required_document(0, "a command document")?)),
            "adminCommand" => {
                database = Some("admin".to_string());
                Some(Op::RunCommand(args.required_document(0, "a command document")?))
            }
            "stats" => Some(Op::DatabaseStats),
            other => return Err(format!("The method db.{other}() is not supported.")),
        };
        segments.pop_front();
        if let Some(op) = op {
            if let Some(extra) = segments.front() {
                return Err(format!("The method {}() is not expected here.", extra.name));
            }
            return Ok(ShellCommand {
                database,
                collection: None,
                op,
            });
        }
    }
    let Some(method) = segments.pop_front() else {
        return Err("Add a method, for example db.orders.find({}).".into());
    };
    let Some(arguments) = method.arguments else {
        return Err(format!("Add brackets after {}.", method.name));
    };
    let mut op = collection_op(&method.name, &arguments)?;
    for modifier in segments {
        let arguments = modifier
            .arguments
            .ok_or_else(|| format!("Add brackets after {}.", modifier.name))?;
        match &mut op {
            Op::Find(spec) => apply_modifier(spec, &modifier.name, &arguments)?,
            Op::Aggregate { .. } if matches!(modifier.name.as_str(), "toArray" | "pretty") => {}
            _ => return Err(format!("The method {}() is not expected here.", modifier.name)),
        }
    }
    Ok(ShellCommand {
        database,
        collection,
        op,
    })
}

fn unquote(text: &str) -> String {
    text.trim().trim_matches(|c| c == '"' || c == '\'').to_string()
}

pub fn parse_statement(text: &str) -> Result<Statement, String> {
    let text = text.trim();
    if let Some(database) = text.strip_prefix("use ") {
        let database = unquote(database);
        let invalid = |c: char| c.is_whitespace() || INVALID_DATABASE_CHARS.contains(c);
        if database.is_empty() || database.contains(invalid) {
            return Err("Use the form: use <database>. Put the next statement on a new line.".into());
        }
        return Ok(Statement::Use(database));
    }
    if let Some(target) = text.strip_prefix("show ") {
        return match target.trim() {
            "dbs" | "databases" => Ok(Statement::ShowDatabases),
            "collections" | "tables" => Ok(Statement::ShowCollections),
            other => Err(format!("show {other} is not supported. Use show dbs or show collections.")),
        };
    }
    let starts_with_db = text.starts_with("db")
        && text[2..]
            .chars()
            .next()
            .is_none_or(|c| c == '.' || c == '[' || c.is_whitespace());
    if !starts_with_db {
        return Err("Start the statement with db, for example db.orders.find({ status: \"PAID\" }).".into());
    }
    parse_command(text).map(Statement::Command)
}

pub fn parse_script(text: &str) -> Result<Vec<Statement>, String> {
    let statements = split_statements(text);
    if statements.is_empty() {
        return Err("Enter a statement, for example db.orders.find({}).".into());
    }
    let count = statements.len();
    statements
        .iter()
        .enumerate()
        .map(|(index, statement)| {
            parse_statement(statement).map_err(|error| {
                if count > 1 {
                    format!("Statement {}: {error}", index + 1)
                } else {
                    error
                }
            })
        })
        .collect()
}

fn collection_reference(collection: &str) -> String {
    let simple = collection
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && collection.chars().next().is_some_and(|c| !c.is_ascii_digit());
    if simple {
        format!("db.{collection}")
    } else {
        format!("db.getCollection({})", serde_json::to_string(collection).unwrap_or_default())
    }
}

pub fn pipeline_text(stages: &[String]) -> String {
    if stages.is_empty() {
        return String::new();
    }
    format!("[\n  {}\n]", stages.join(",\n  "))
}

pub fn fields_pipeline(filter: &str, sort: &str) -> String {
    let stage = |name: &str, text: &str| {
        let text = text.trim();
        (!text.is_empty()).then(|| format!("{{ {name}: {text} }}"))
    };
    let stages: Vec<String> = [stage("$match", filter), stage("$sort", sort)]
        .into_iter()
        .flatten()
        .collect();
    pipeline_text(&stages)
}

pub fn aggregate_statement(collection: &str, pipeline: &str) -> String {
    let pipeline = pipeline.trim();
    format!(
        "{}.aggregate({})",
        collection_reference(collection),
        if pipeline.is_empty() { "[]" } else { pipeline }
    )
}

pub fn aggregate_pipeline(statement: &Statement) -> Option<String> {
    let Statement::Command(ShellCommand {
        op: Op::Aggregate { pipeline },
        ..
    }) = statement
    else {
        return None;
    };
    let stages: Vec<String> = pipeline
        .iter()
        .map(|stage| shell_text(&Bson::Document(stage.clone())))
        .collect();
    Some(pipeline_text(&stages))
}

pub fn find_statement(
    collection: &str,
    filter: &str,
    sort: &str,
    limit: &str,
) -> String {
    let mut text = collection_reference(collection);
    let filter = filter.trim();
    text.push_str(&format!(".find({})", if filter.is_empty() { "{}" } else { filter }));
    if !sort.trim().is_empty() {
        text.push_str(&format!(".sort({})", sort.trim()));
    }
    if !limit.trim().is_empty() {
        text.push_str(&format!(".limit({})", limit.trim()));
    }
    text
}

pub fn find_fields(statement: &Statement) -> Option<(String, String, String)> {
    let Statement::Command(ShellCommand {
        op: Op::Find(spec), ..
    }) = statement
    else {
        return None;
    };
    if spec.projection.is_some() || spec.skip.is_some() || spec.count {
        return None;
    }
    let text = |document: &Document| {
        if document.is_empty() {
            String::new()
        } else {
            shell_text(&Bson::Document(document.clone()))
        }
    };
    Some((
        text(&spec.filter),
        spec.sort.as_ref().map(text).unwrap_or_default(),
        spec.limit.map(|limit| limit.to_string()).unwrap_or_default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::doc;

    fn command(text: &str) -> ShellCommand {
        match parse_statement(text).unwrap() {
            Statement::Command(command) => command,
            other => panic!("not a command: {other:?}"),
        }
    }

    #[test]
    fn parses_a_find_with_modifiers() {
        let parsed = command(r#"db.orders.find({ status: "PAID", total: { $gte: 100 } }, { total: 1 }).sort({ total: -1 }).skip(10).limit(20)"#);
        assert_eq!(parsed.database, None);
        assert_eq!(parsed.collection.as_deref(), Some("orders"));
        assert_eq!(
            parsed.op,
            Op::Find(FindSpec {
                filter: doc! { "status": "PAID", "total": { "$gte": 100 } },
                projection: Some(doc! { "total": 1 }),
                sort: Some(doc! { "total": -1 }),
                skip: Some(10),
                limit: Some(20),
                count: false,
            })
        );
    }

    #[test]
    fn parses_the_collection_forms() {
        assert_eq!(command("db.system.profile.find()").collection.as_deref(), Some("system.profile"));
        assert_eq!(command(r#"db["my-orders"].find()"#).collection.as_deref(), Some("my-orders"));
        assert_eq!(command("db.getCollection('my orders').find()").collection.as_deref(), Some("my orders"));
        let other = command(r#"db.getSiblingDB("shop").orders.countDocuments({ a: 1 })"#);
        assert_eq!(other.database.as_deref(), Some("shop"));
        assert_eq!(other.op, Op::Count { filter: doc! { "a": 1 } });
    }

    #[test]
    fn parses_the_write_methods() {
        assert_eq!(command("db.a.insertOne({ x: 1 })").op, Op::InsertOne(doc! { "x": 1 }));
        assert_eq!(
            command("db.a.insertMany([{ x: 1 }, { x: 2 }])").op,
            Op::InsertMany(vec![doc! { "x": 1 }, doc! { "x": 2 }])
        );
        assert_eq!(
            command("db.a.updateMany({ x: 1 }, { $set: { y: 2 } }, { upsert: true })").op,
            Op::Update {
                filter: doc! { "x": 1 },
                update: UpdateSpec::Document(doc! { "$set": { "y": 2 } }),
                many: true,
                upsert: true,
            }
        );
        assert_eq!(
            command("db.a.replaceOne({ x: 1 }, { x: 3 })").op,
            Op::Replace {
                filter: doc! { "x": 1 },
                replacement: doc! { "x": 3 },
                upsert: false,
            }
        );
        assert_eq!(
            command("db.a.deleteOne({ x: 1 })").op,
            Op::Delete {
                filter: doc! { "x": 1 },
                many: false,
            }
        );
    }

    #[test]
    fn a_write_needs_a_filter() {
        assert!(parse_statement("db.a.deleteMany()").unwrap_err().contains("needs a filter"));
        assert!(parse_statement("db.a.updateMany()").unwrap_err().contains("needs a filter"));
        assert!(parse_statement("db.a.updateOne({ x: 1 })").unwrap_err().contains("needs an update"));
    }

    #[test]
    fn parses_aggregate_and_index_methods() {
        assert_eq!(
            command("db.a.aggregate([{ $match: { x: 1 } }, { $count: 'n' }]).toArray()").op,
            Op::Aggregate {
                pipeline: vec![doc! { "$match": { "x": 1 } }, doc! { "$count": "n" }],
            }
        );
        assert_eq!(
            command("db.a.createIndex({ status: 1, total: -1 }, { unique: true })").op,
            Op::CreateIndex {
                keys: doc! { "status": 1, "total": -1 },
                options: doc! { "unique": true },
            }
        );
        assert_eq!(command("db.a.dropIndex('status_1')").op, Op::DropIndex(IndexTarget::Name("status_1".into())));
        assert_eq!(command("db.a.getIndexes()").op, Op::GetIndexes);
    }

    #[test]
    fn parses_the_database_methods() {
        assert_eq!(command("db.getCollectionNames()").op, Op::CollectionNames);
        assert_eq!(command("db.runCommand({ ping: 1 })").op, Op::RunCommand(doc! { "ping": 1 }));
        assert_eq!(command("db.adminCommand({ listDatabases: 1 })").database.as_deref(), Some("admin"));
        assert_eq!(parse_statement("use shop").unwrap(), Statement::Use("shop".into()));
        assert_eq!(parse_statement("use shop-test_2").unwrap(), Statement::Use("shop-test_2".into()));
        assert!(parse_statement("use admindb.getCollectionNames()").is_err());
        assert!(parse_statement("use a b").is_err());
        assert_eq!(parse_statement("show dbs").unwrap(), Statement::ShowDatabases);
        assert_eq!(parse_statement("show collections").unwrap(), Statement::ShowCollections);
    }

    #[test]
    fn finds_the_statement_at_the_cursor() {
        let script = "db.a.find({})\n\ndb.b.find({ x: 1 })\n  .limit(5)\n// note\ndb.c.drop(); db.d.find()";
        let second = "db.b.find({ x: 1 })\n  .limit(5)";
        let at = |cursor| statement_at(script, cursor).unwrap();
        assert_eq!(at(0), "db.a.find({})");
        assert_eq!(at(13), "db.a.find({})");
        assert_eq!(at(14), "db.a.find({})");
        assert_eq!(at(15), second);
        assert_eq!(at(40), second);
        assert_eq!(at(50), second);
        assert_eq!(at(60), "db.c.drop()");
        assert_eq!(at(67), "db.c.drop()");
        assert_eq!(at(68), "db.d.find()");
        assert_eq!(at(script.len()), "db.d.find()");
        assert_eq!(at(1_000), "db.d.find()");
        assert_eq!(statements_at(script, 40), (split_statements(script), 1));
        assert_eq!(statement_at("\n\n  db.a.find()", 0).unwrap(), "db.a.find()");
        assert_eq!(statement_at("", 0), None);
        assert_eq!(statement_at("// only a comment", 3), None);
    }

    #[test]
    fn counts_the_cursor_in_bytes() {
        let script = "db.a.find({ n: \"é\" })\ndb.b.find()";
        assert_eq!(statement_at(script, 22).unwrap(), "db.a.find({ n: \"é\" })");
        assert_eq!(statement_at(script, 23).unwrap(), "db.b.find()");
    }

    #[test]
    fn splits_statements() {
        let script = "use shop;\n// a comment with ; and db.x\ndb.orders.find({ note: \"a;b\" })\n  .sort({ total: -1 })\ndb.orders.countDocuments({ tag: /;x/ }); db.a.drop()";
        assert_eq!(
            split_statements(script),
            [
                "use shop",
                "db.orders.find({ note: \"a;b\" })\n  .sort({ total: -1 })",
                "db.orders.countDocuments({ tag: /;x/ })",
                "db.a.drop()"
            ]
        );
        assert_eq!(parse_script(script).unwrap().len(), 4);
        assert!(parse_script("  \n").is_err());
        assert!(parse_script("use shop; db.a.explode()").unwrap_err().starts_with("Statement 2: "));
        assert!(parse_script("db.a.explode()").unwrap_err().starts_with("The method"));
        assert!(parse_statement("db.a.drop()").unwrap().changes_schema());
        assert!(!parse_statement("db.a.find()").unwrap().changes_schema());
    }

    #[test]
    fn reports_statements_that_are_not_valid() {
        assert!(parse_statement("select 1").unwrap_err().contains("Start the statement with db"));
        assert!(parse_statement("db.orders").unwrap_err().contains("Add a method"));
        assert!(parse_statement("db.orders.find({ a: 1 }").unwrap_err().contains("not closed"));
        assert!(parse_statement("db.orders.explode()").unwrap_err().contains("not supported"));
        assert!(parse_statement("db.orders.find().explain()").unwrap_err().contains("not supported"));
        assert!(parse_statement("db.orders.find({ a: })").is_err());
    }

    #[test]
    fn converts_between_the_fields_and_the_text() {
        assert_eq!(
            find_statement("orders", "{ status: \"PAID\" }", "{ total: -1 }", "50"),
            "db.orders.find({ status: \"PAID\" }).sort({ total: -1 }).limit(50)"
        );
        assert_eq!(find_statement("my-orders", "", "", ""), "db.getCollection(\"my-orders\").find({})");
        let statement = parse_statement("db.orders.find({ status: \"PAID\" }).sort({ total: -1 }).limit(50)").unwrap();
        assert_eq!(statement.target(), Some((None, "orders")));
        assert_eq!(
            find_fields(&statement),
            Some(("{ status: \"PAID\" }".into(), "{ total: -1 }".into(), "50".into()))
        );
        assert_eq!(find_fields(&parse_statement("db.orders.find().skip(5)").unwrap()), None);
        assert_eq!(find_fields(&parse_statement("db.orders.drop()").unwrap()), None);
    }

    #[test]
    fn finds_the_statements_with_documents_that_heimlich_can_edit() {
        let editable = |text: &str| {
            parse_statement(text)
                .unwrap()
                .editable_find()
                .map(|(database, collection)| (database.map(str::to_string), collection.to_string()))
        };
        assert_eq!(editable("db.orders.find({ a: 1 }).sort({ a: 1 }).limit(5)"), Some((None, "orders".into())));
        assert_eq!(
            editable("db.getSiblingDB('shop').orders.findOne({ a: 1 })"),
            Some((Some("shop".into()), "orders".into()))
        );
        assert_eq!(editable("db.orders.find({}, { a: 1 })"), None);
        assert_eq!(editable("db.orders.findOne({}, { a: 1 })"), None);
        assert_eq!(editable("db.orders.find().count()"), None);
        assert_eq!(editable("db.orders.aggregate([])"), None);
        assert_eq!(editable("db.orders.distinct('a')"), None);
        assert_eq!(editable("show dbs"), None);
    }

    #[test]
    fn converts_between_the_pipeline_and_the_text() {
        assert_eq!(fields_pipeline(" ", ""), "");
        assert_eq!(
            fields_pipeline("{ status: \"PAID\" }", " { total: -1 } "),
            "[\n  { $match: { status: \"PAID\" } },\n  { $sort: { total: -1 } }\n]"
        );
        assert_eq!(fields_pipeline("", "{ total: -1 }"), "[\n  { $sort: { total: -1 } }\n]");
        assert_eq!(aggregate_statement("orders", ""), "db.orders.aggregate([])");
        assert_eq!(
            aggregate_statement("my-orders", " [ { $count: \"n\" } ] "),
            "db.getCollection(\"my-orders\").aggregate([ { $count: \"n\" } ])"
        );
        let statement = parse_statement(
            "db.orders.aggregate([{ $match: { status: 'PAID' } }, { $group: { _id: '$city', total: { $sum: '$total' } } }])",
        )
        .unwrap();
        assert_eq!(
            aggregate_pipeline(&statement).unwrap(),
            "[\n  { $match: { status: \"PAID\" } },\n  { $group: { _id: \"$city\", total: { $sum: \"$total\" } } }\n]"
        );
        assert_eq!(aggregate_pipeline(&parse_statement("db.orders.aggregate()").unwrap()).unwrap(), "");
        assert_eq!(aggregate_pipeline(&parse_statement("db.orders.find()").unwrap()), None);
    }
}
