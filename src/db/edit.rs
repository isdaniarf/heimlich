use mongodb::bson::oid::ObjectId;
use mongodb::bson::{Bson, DateTime, Decimal128, Document, doc};

use super::postgres::quote_identifier;
use super::shell_json::{normalize_date, parse_value, shell_text};

pub const ID_FIELD: &str = "_id";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValueType {
    String,
    Int32,
    Int64,
    Double,
    Decimal,
    Boolean,
    Null,
    Date,
    ObjectId,
    Document,
    Array,
    Other,
}

impl ValueType {
    pub const CHOICES: [ValueType; 11] = [
        ValueType::String,
        ValueType::Int32,
        ValueType::Int64,
        ValueType::Double,
        ValueType::Decimal,
        ValueType::Boolean,
        ValueType::Null,
        ValueType::Date,
        ValueType::ObjectId,
        ValueType::Document,
        ValueType::Array,
    ];

    pub fn of(value: &Bson) -> Self {
        match value {
            Bson::String(_) => ValueType::String,
            Bson::Int32(_) => ValueType::Int32,
            Bson::Int64(_) => ValueType::Int64,
            Bson::Double(_) => ValueType::Double,
            Bson::Decimal128(_) => ValueType::Decimal,
            Bson::Boolean(_) => ValueType::Boolean,
            Bson::Null | Bson::Undefined => ValueType::Null,
            Bson::DateTime(_) => ValueType::Date,
            Bson::ObjectId(_) => ValueType::ObjectId,
            Bson::Document(_) => ValueType::Document,
            Bson::Array(_) => ValueType::Array,
            _ => ValueType::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ValueType::String => "String",
            ValueType::Int32 => "Int32",
            ValueType::Int64 => "Int64",
            ValueType::Double => "Double",
            ValueType::Decimal => "Decimal128",
            ValueType::Boolean => "Boolean",
            ValueType::Null => "Null",
            ValueType::Date => "Date",
            ValueType::ObjectId => "ObjectId",
            ValueType::Document => "Object",
            ValueType::Array => "Array",
            ValueType::Other => "Other",
        }
    }

    pub fn is_container(self) -> bool {
        matches!(self, ValueType::Document | ValueType::Array)
    }
}

fn double_text(number: f64) -> String {
    if number.is_nan() {
        "NaN".into()
    } else if number.is_infinite() {
        if number > 0. { "Infinity".into() } else { "-Infinity".into() }
    } else {
        number.to_string()
    }
}

pub fn edit_text(value: &Bson) -> String {
    match value {
        Bson::String(text) => text.clone(),
        Bson::Int32(number) => number.to_string(),
        Bson::Int64(number) => number.to_string(),
        Bson::Double(number) => double_text(*number),
        Bson::Decimal128(number) => number.to_string(),
        Bson::Boolean(flag) => flag.to_string(),
        Bson::Null | Bson::Undefined => String::new(),
        Bson::ObjectId(id) => id.to_hex(),
        Bson::DateTime(date) => date
            .try_to_rfc3339_string()
            .unwrap_or_else(|_| shell_text(value)),
        other => shell_text(other),
    }
}

fn parse_double(text: &str) -> Option<f64> {
    match text {
        "NaN" => Some(f64::NAN),
        "Infinity" => Some(f64::INFINITY),
        "-Infinity" => Some(f64::NEG_INFINITY),
        other => other.parse::<f64>().ok().filter(|number| number.is_finite()),
    }
}

pub fn parse_typed(value_type: ValueType, text: &str) -> Result<Bson, String> {
    let trimmed = text.trim();
    match value_type {
        ValueType::String => Ok(Bson::String(text.to_string())),
        ValueType::Int32 => trimmed
            .parse::<i32>()
            .map(Bson::Int32)
            .map_err(|_| format!("Enter a whole number from {} to {}.", i32::MIN, i32::MAX)),
        ValueType::Int64 => trimmed
            .parse::<i64>()
            .map(Bson::Int64)
            .map_err(|_| "Enter a whole number.".to_string()),
        ValueType::Double => parse_double(trimmed)
            .map(Bson::Double)
            .ok_or_else(|| "Enter a number.".to_string()),
        ValueType::Decimal => trimmed
            .parse::<Decimal128>()
            .map(Bson::Decimal128)
            .map_err(|_| "Enter a decimal number.".to_string()),
        ValueType::Boolean => match trimmed {
            "true" => Ok(Bson::Boolean(true)),
            "false" => Ok(Bson::Boolean(false)),
            _ => Err("Enter true or false.".to_string()),
        },
        ValueType::Null => Ok(Bson::Null),
        ValueType::Date => DateTime::parse_rfc3339_str(normalize_date(trimmed))
            .map(Bson::DateTime)
            .map_err(|_| "Enter a date, for example 2026-01-31 or 2026-01-31T10:00:00Z.".to_string()),
        ValueType::ObjectId => ObjectId::parse_str(trimmed)
            .map(Bson::ObjectId)
            .map_err(|_| "Enter the 24 hexadecimal characters of an ObjectId.".to_string()),
        ValueType::Document => match parse_value(text) {
            Ok(value @ Bson::Document(_)) => Ok(value),
            _ => Err("Enter an object, for example { name: \"Ana\" }.".to_string()),
        },
        ValueType::Array => match parse_value(text) {
            Ok(value @ Bson::Array(_)) => Ok(value),
            _ => Err("Enter a list, for example [1, 2].".to_string()),
        },
        ValueType::Other => parse_value(text).map_err(|_| "Enter a value in shell syntax.".to_string()),
    }
}

pub fn parse_edit(current: Option<&Bson>, text: &str) -> Result<Bson, String> {
    let trimmed = text.trim();
    match current {
        None | Some(Bson::Null) | Some(Bson::Undefined) => {
            Ok(parse_value(text).unwrap_or_else(|_| Bson::String(text.to_string())))
        }
        Some(Bson::Int32(_)) => parse_typed(ValueType::Int32, text)
            .or_else(|_| parse_typed(ValueType::Int64, text))
            .or_else(|_| parse_typed(ValueType::Double, text))
            .map_err(|_| "Enter a number.".to_string()),
        Some(Bson::Int64(_)) => parse_typed(ValueType::Int64, text)
            .or_else(|_| parse_typed(ValueType::Double, text))
            .map_err(|_| "Enter a number.".to_string()),
        Some(Bson::Document(_) | Bson::Array(_)) => {
            parse_value(text).map_err(|_| "Enter a value in shell syntax.".to_string())
        }
        Some(Bson::DateTime(_)) if trimmed.starts_with('{') => parse_typed(ValueType::Other, text),
        Some(value) => parse_typed(ValueType::of(value), text),
    }
}

fn default_value(value_type: ValueType) -> Bson {
    match value_type {
        ValueType::String => Bson::String(String::new()),
        ValueType::Int32 => Bson::Int32(0),
        ValueType::Int64 => Bson::Int64(0),
        ValueType::Double => Bson::Double(0.),
        ValueType::Decimal => "0"
            .parse::<Decimal128>()
            .map(Bson::Decimal128)
            .unwrap_or(Bson::Null),
        ValueType::Boolean => Bson::Boolean(false),
        ValueType::Null | ValueType::Other => Bson::Null,
        ValueType::Date => Bson::DateTime(DateTime::now()),
        ValueType::ObjectId => Bson::ObjectId(ObjectId::new()),
        ValueType::Document => Bson::Document(Document::new()),
        ValueType::Array => Bson::Array(Vec::new()),
    }
}

fn as_number(value: &Bson) -> Option<f64> {
    match value {
        Bson::Int32(number) => Some(*number as f64),
        Bson::Int64(number) => Some(*number as f64),
        Bson::Double(number) => Some(*number),
        _ => None,
    }
}

pub fn convert(value: &Bson, target: ValueType) -> Bson {
    if ValueType::of(value) == target {
        return value.clone();
    }
    if let Some(number) = as_number(value).filter(|number| number.is_finite()) {
        let whole = number.trunc();
        match target {
            ValueType::Int32 if whole >= i32::MIN as f64 && whole <= i32::MAX as f64 => {
                return Bson::Int32(whole as i32);
            }
            ValueType::Int64 if whole >= i64::MIN as f64 && whole < i64::MAX as f64 => {
                return Bson::Int64(whole as i64);
            }
            ValueType::Double => return Bson::Double(number),
            _ => {}
        }
    }
    if matches!(value, Bson::Null | Bson::Undefined) {
        return default_value(target);
    }
    parse_typed(target, &edit_text(value)).unwrap_or_else(|_| default_value(target))
}

pub fn value_at<'a>(root: &'a Bson, path: &[String]) -> Option<&'a Bson> {
    let mut value = root;
    for part in path {
        value = match value {
            Bson::Document(fields) => fields.get(part)?,
            Bson::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

fn value_at_mut<'a>(root: &'a mut Bson, path: &[String]) -> Option<&'a mut Bson> {
    let mut value = root;
    for part in path {
        value = match value {
            Bson::Document(fields) => fields.get_mut(part)?,
            Bson::Array(items) => items.get_mut(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(value)
}

pub fn set_value(root: &mut Bson, path: &[String], value: Bson) -> bool {
    let Some((last, parent)) = path.split_last() else {
        return false;
    };
    match value_at_mut(root, parent) {
        Some(Bson::Document(fields)) => {
            fields.insert(last.clone(), value);
            true
        }
        Some(Bson::Array(items)) => match last.parse::<usize>().ok().and_then(|index| items.get_mut(index)) {
            Some(item) => {
                *item = value;
                true
            }
            None => false,
        },
        _ => false,
    }
}

pub fn remove_value(root: &mut Bson, path: &[String]) -> bool {
    let Some((last, parent)) = path.split_last() else {
        return false;
    };
    match value_at_mut(root, parent) {
        Some(Bson::Document(fields)) => fields.remove(last).is_some(),
        Some(Bson::Array(items)) => match last.parse::<usize>() {
            Ok(index) if index < items.len() => {
                items.remove(index);
                true
            }
            _ => false,
        },
        _ => false,
    }
}

pub fn check_field_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Enter a field name.".to_string());
    }
    if name.contains('.') || name.starts_with('$') {
        return Err("A field name must not contain a period or start with $.".to_string());
    }
    Ok(())
}

pub fn rename_key(root: &mut Bson, path: &[String], name: &str) -> Result<Vec<String>, String> {
    let Some((last, parent)) = path.split_last() else {
        return Err("This row has no field name.".to_string());
    };
    if last == name {
        return Ok(path.to_vec());
    }
    check_field_name(name)?;
    let Some(Bson::Document(fields)) = value_at_mut(root, parent) else {
        return Err("A list item has no field name.".to_string());
    };
    if fields.contains_key(name) {
        return Err(format!("The object already has a field with the name {name}."));
    }
    let renamed: Document = std::mem::take(fields)
        .into_iter()
        .map(|(key, value)| if key == *last { (name.to_string(), value) } else { (key, value) })
        .collect();
    *fields = renamed;
    let mut path = parent.to_vec();
    path.push(name.to_string());
    Ok(path)
}

pub fn add_child(root: &mut Bson, parent: &[String]) -> Option<Vec<String>> {
    let key = match value_at_mut(root, parent)? {
        Bson::Document(fields) => {
            let mut name = "newField".to_string();
            let mut number = 2;
            while fields.contains_key(&name) {
                name = format!("newField{number}");
                number += 1;
            }
            fields.insert(name.clone(), Bson::Null);
            name
        }
        Bson::Array(items) => {
            items.push(Bson::Null);
            (items.len() - 1).to_string()
        }
        _ => return None,
    };
    let mut path = parent.to_vec();
    path.push(key);
    Some(path)
}

#[derive(Clone, Debug, PartialEq)]
pub struct DocumentUpdate {
    pub filter: Document,
    pub update: Document,
}

pub fn changed_fields(original: &Document, draft: &Document) -> Vec<String> {
    let mut names: Vec<String> = draft
        .iter()
        .filter(|(name, value)| original.get(name.as_str()) != Some(*value))
        .map(|(name, _)| name.clone())
        .collect();
    names.extend(
        original
            .keys()
            .filter(|name| !draft.contains_key(name.as_str()))
            .cloned(),
    );
    names
}

pub fn document_update(original: &Document, draft: &Document) -> Result<Option<DocumentUpdate>, String> {
    let Some(id) = original.get(ID_FIELD) else {
        return Err("The document has no _id field, so Heimlich cannot save it.".to_string());
    };
    if draft.get(ID_FIELD) != Some(id) {
        return Err("You cannot change the _id field.".to_string());
    }
    let names = changed_fields(original, draft);
    if names.is_empty() {
        return Ok(None);
    }
    let mut filter = doc! { ID_FIELD: id.clone() };
    let mut set = Document::new();
    let mut unset = Document::new();
    for name in names {
        check_field_name(&name).map_err(|_| {
            format!("Heimlich cannot save the field {name}, because its name contains a period or starts with $.")
        })?;
        match original.get(&name) {
            Some(value) => filter.insert(name.clone(), doc! { "$eq": value.clone() }),
            None => filter.insert(name.clone(), doc! { "$exists": false }),
        };
        match draft.get(&name) {
            Some(value) => set.insert(name, value.clone()),
            None => unset.insert(name, ""),
        };
    }
    let mut update = Document::new();
    if !set.is_empty() {
        update.insert("$set", set);
    }
    if !unset.is_empty() {
        update.insert("$unset", unset);
    }
    Ok(Some(DocumentUpdate { filter, update }))
}

pub fn sql_literal(text: &str) -> String {
    let doubled = text.replace('\'', "''");
    if text.contains('\\') {
        format!("E'{}'", doubled.replace('\\', "\\\\"))
    } else {
        format!("'{doubled}'")
    }
}

pub fn changed_cells(original: &[Option<String>], draft: &[Option<String>]) -> Vec<usize> {
    (0..original.len().min(draft.len()))
        .filter(|index| original[*index] != draft[*index])
        .collect()
}

pub fn row_update(
    table: &str,
    columns: &[String],
    key_columns: &[String],
    original: &[Option<String>],
    draft: &[Option<String>],
) -> Result<Option<String>, String> {
    let changed = changed_cells(original, draft);
    if changed.is_empty() {
        return Ok(None);
    }
    let assignments: Vec<String> = changed
        .into_iter()
        .filter_map(|index| {
            let value = draft[index].as_deref().map_or("NULL".to_string(), sql_literal);
            Some(format!("{} = {value}", quote_identifier(columns.get(index)?)))
        })
        .collect();
    let mut conditions = Vec::new();
    for key in key_columns {
        let value = columns
            .iter()
            .position(|column| column == key)
            .and_then(|index| original.get(index)?.as_deref());
        let Some(value) = value else {
            return Err(format!("The result has no value for the primary key column {key}."));
        };
        conditions.push(format!("{} = {}", quote_identifier(key), sql_literal(value)));
    }
    if conditions.is_empty() {
        return Err("The table has no primary key, so Heimlich cannot save the record.".to_string());
    }
    Ok(Some(format!(
        "UPDATE {table} SET {} WHERE {} RETURNING *",
        assignments.join(", "),
        conditions.join(" AND ")
    )))
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Quoted,
    Text,
    Symbol(char),
}

fn sql_tokens(sql: &str) -> Option<Vec<(Token, usize, usize, usize)>> {
    let chars: Vec<(usize, char)> = sql.char_indices().collect();
    let end_of = |index: usize| chars.get(index).map_or(sql.len(), |(offset, _)| *offset);
    let mut tokens = Vec::new();
    let mut depth = 0usize;
    let mut index = 0;
    while index < chars.len() {
        let (start, c) = chars[index];
        let next = chars.get(index + 1).map(|(_, c)| *c);
        if c.is_whitespace() {
            index += 1;
        } else if c == '-' && next == Some('-') {
            while index < chars.len() && chars[index].1 != '\n' {
                index += 1;
            }
        } else if c == '/' && next == Some('*') {
            index += 2;
            while index < chars.len() && !(chars[index].1 == '*' && chars.get(index + 1).map(|(_, c)| *c) == Some('/')) {
                index += 1;
            }
            index += 2;
        } else if c == '"' || c == '\'' {
            index += 1;
            loop {
                match chars.get(index).map(|(_, c)| *c) {
                    None => return None,
                    Some(other) if other == c => {
                        if chars.get(index + 1).map(|(_, c)| *c) == Some(c) {
                            index += 2;
                        } else {
                            index += 1;
                            break;
                        }
                    }
                    Some('\\') if c == '\'' => return None,
                    Some(_) => index += 1,
                }
            }
            let token = if c == '"' { Token::Quoted } else { Token::Text };
            tokens.push((token, start, end_of(index), depth));
        } else if c.is_alphanumeric() || c == '_' {
            while index < chars.len() && (chars[index].1.is_alphanumeric() || chars[index].1 == '_') {
                index += 1;
            }
            let word = sql[start..end_of(index)].to_lowercase();
            tokens.push((Token::Word(word), start, end_of(index), depth));
        } else if c == '$' {
            return None;
        } else {
            if c == ')' {
                depth = depth.checked_sub(1)?;
            }
            tokens.push((Token::Symbol(c), start, end_of(index + 1), depth));
            if c == '(' {
                depth += 1;
            }
            index += 1;
        }
    }
    (depth == 0).then_some(tokens)
}

const CLAUSE_WORDS: [&str; 6] = ["where", "order", "limit", "offset", "fetch", "for"];
const OTHER_SOURCE_WORDS: [&str; 9] = [
    "union",
    "intersect",
    "except",
    "join",
    "group",
    "having",
    "window",
    "into",
    "tablesample",
];

pub fn single_table(sql: &str) -> Option<String> {
    let mut tokens = sql_tokens(sql)?;
    while matches!(tokens.last(), Some((Token::Symbol(';'), ..))) {
        tokens.pop();
    }
    let word = |index: usize, expected: &str| {
        matches!(tokens.get(index), Some((Token::Word(word), ..)) if word == expected)
    };
    let symbol = |index: usize, expected: char| {
        matches!(tokens.get(index), Some((Token::Symbol(symbol), ..)) if *symbol == expected)
    };
    let name = |index: usize| match tokens.get(index) {
        Some((Token::Quoted, ..)) => true,
        Some((Token::Word(word), ..)) => {
            !CLAUSE_WORDS.contains(&word.as_str()) && !["only", "lateral", "select"].contains(&word.as_str())
        }
        _ => false,
    };
    if !(word(0, "select") && symbol(1, '*') && word(2, "from") && name(3)) {
        return None;
    }
    let last = if symbol(4, '.') && name(5) { 5 } else { 3 };
    let table = sql[tokens[3].1..tokens[last].2].to_string();
    let rest = &tokens[last + 1..];
    match rest.first() {
        None => {}
        Some((Token::Word(word), ..)) if CLAUSE_WORDS.contains(&word.as_str()) => {}
        Some(_) => return None,
    }
    let other_source = rest.iter().any(|(token, _, _, depth)| match token {
        Token::Symbol(';') => true,
        Token::Word(word) => *depth == 0 && OTHER_SOURCE_WORDS.contains(&word.as_str()),
        _ => false,
    });
    (!other_source).then_some(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    fn order() -> Document {
        doc! {
            "_id": 7,
            "status": "PAID",
            "total": 29.25,
            "qty": 3,
            "customer": { "name": "Ana", "tags": ["a", "b"] },
            "note": Bson::Null,
        }
    }

    #[test]
    fn shows_a_value_as_edit_text() {
        let id = ObjectId::parse_str("65f0c0a1b2c3d4e5f6a7b8c9").unwrap();
        assert_eq!(edit_text(&Bson::String("PA\"ID".into())), "PA\"ID");
        assert_eq!(edit_text(&Bson::Int32(3)), "3");
        assert_eq!(edit_text(&Bson::Int64(9_007_199_254_740_993)), "9007199254740993");
        assert_eq!(edit_text(&Bson::Double(29.25)), "29.25");
        assert_eq!(edit_text(&Bson::Double(f64::NEG_INFINITY)), "-Infinity");
        assert_eq!(edit_text(&Bson::Boolean(true)), "true");
        assert_eq!(edit_text(&Bson::Null), "");
        assert_eq!(edit_text(&Bson::ObjectId(id)), "65f0c0a1b2c3d4e5f6a7b8c9");
        assert_eq!(
            edit_text(&Bson::DateTime(DateTime::from_millis(1_709_288_430_000))),
            "2024-03-01T10:20:30Z"
        );
        assert_eq!(edit_text(&Bson::Document(doc! { "a": [1, "x"] })), "{ a: [1, \"x\"] }");
    }

    #[test]
    fn parses_text_for_each_type() {
        assert_eq!(parse_typed(ValueType::String, " 5 ").unwrap(), Bson::String(" 5 ".into()));
        assert_eq!(parse_typed(ValueType::Int32, " 5 ").unwrap(), Bson::Int32(5));
        assert!(parse_typed(ValueType::Int32, "5000000000").unwrap_err().contains("2147483647"));
        assert_eq!(parse_typed(ValueType::Int64, "5000000000").unwrap(), Bson::Int64(5_000_000_000));
        assert_eq!(parse_typed(ValueType::Double, "5").unwrap(), Bson::Double(5.));
        assert!(matches!(parse_typed(ValueType::Double, "NaN").unwrap(), Bson::Double(number) if number.is_nan()));
        assert!(parse_typed(ValueType::Double, "five").is_err());
        assert_eq!(
            parse_typed(ValueType::Decimal, "1.50").unwrap(),
            Bson::Decimal128("1.50".parse().unwrap())
        );
        assert_eq!(parse_typed(ValueType::Boolean, "false").unwrap(), Bson::Boolean(false));
        assert!(parse_typed(ValueType::Boolean, "yes").is_err());
        assert_eq!(parse_typed(ValueType::Null, "x").unwrap(), Bson::Null);
        assert_eq!(
            parse_typed(ValueType::Date, "2024-03-01").unwrap(),
            Bson::DateTime(DateTime::from_millis(1_709_251_200_000))
        );
        assert!(parse_typed(ValueType::Date, "tomorrow").is_err());
        assert!(matches!(
            parse_typed(ValueType::ObjectId, "65f0c0a1b2c3d4e5f6a7b8c9").unwrap(),
            Bson::ObjectId(_)
        ));
        assert!(parse_typed(ValueType::ObjectId, "65f0").is_err());
        assert_eq!(
            parse_typed(ValueType::Document, "{ a: 1 }").unwrap(),
            Bson::Document(doc! { "a": 1 })
        );
        assert!(parse_typed(ValueType::Document, "[1]").is_err());
        assert_eq!(parse_typed(ValueType::Array, "[1]").unwrap(), Bson::Array(vec![Bson::Int32(1)]));
        assert!(parse_typed(ValueType::Array, "{ a: 1 }").is_err());
    }

    #[test]
    fn an_edit_keeps_the_type_of_the_value() {
        assert_eq!(parse_edit(Some(&Bson::String("a".into())), "5").unwrap(), Bson::String("5".into()));
        assert_eq!(parse_edit(Some(&Bson::Int32(1)), "5").unwrap(), Bson::Int32(5));
        assert_eq!(parse_edit(Some(&Bson::Int32(1)), "5000000000").unwrap(), Bson::Int64(5_000_000_000));
        assert_eq!(parse_edit(Some(&Bson::Int32(1)), "5.5").unwrap(), Bson::Double(5.5));
        assert_eq!(parse_edit(Some(&Bson::Int64(1)), "5").unwrap(), Bson::Int64(5));
        assert_eq!(parse_edit(Some(&Bson::Double(1.5)), "5").unwrap(), Bson::Double(5.));
        assert_eq!(parse_edit(Some(&Bson::Int32(1)), "five").unwrap_err(), "Enter a number.");
        assert_eq!(parse_edit(Some(&Bson::Boolean(true)), "false").unwrap(), Bson::Boolean(false));
        assert_eq!(
            parse_edit(Some(&Bson::Document(doc! {})), "{ a: NumberLong(5) }").unwrap(),
            Bson::Document(doc! { "a": 5_i64 })
        );
        assert_eq!(
            parse_edit(Some(&Bson::Array(Vec::new())), "\"text\"").unwrap(),
            Bson::String("text".into())
        );
    }

    #[test]
    fn an_edit_of_an_empty_value_finds_the_type() {
        for current in [None, Some(&Bson::Null)] {
            assert_eq!(parse_edit(current, "5").unwrap(), Bson::Int32(5));
            assert_eq!(parse_edit(current, "true").unwrap(), Bson::Boolean(true));
            assert_eq!(parse_edit(current, "hello world").unwrap(), Bson::String("hello world".into()));
            assert_eq!(parse_edit(current, "\"5\"").unwrap(), Bson::String("5".into()));
            assert_eq!(parse_edit(current, "{ a: 1 }").unwrap(), Bson::Document(doc! { "a": 1 }));
            assert_eq!(parse_edit(current, "null").unwrap(), Bson::Null);
        }
    }

    #[test]
    fn converts_a_value_to_a_different_type() {
        assert_eq!(convert(&Bson::String("42".into()), ValueType::Int32), Bson::Int32(42));
        assert_eq!(convert(&Bson::String("abc".into()), ValueType::Int32), Bson::Int32(0));
        assert_eq!(convert(&Bson::Int32(42), ValueType::String), Bson::String("42".into()));
        assert_eq!(convert(&Bson::Double(29.75), ValueType::Int32), Bson::Int32(29));
        assert_eq!(convert(&Bson::Double(-29.75), ValueType::Int64), Bson::Int64(-29));
        assert_eq!(convert(&Bson::Int32(5), ValueType::Double), Bson::Double(5.));
        assert_eq!(convert(&Bson::Double(1e12), ValueType::Int32), Bson::Int32(0));
        assert_eq!(convert(&Bson::Int32(5), ValueType::Null), Bson::Null);
        assert_eq!(convert(&Bson::Null, ValueType::String), Bson::String(String::new()));
        assert_eq!(convert(&Bson::String("x".into()), ValueType::Document), Bson::Document(doc! {}));
        assert_eq!(
            convert(&Bson::String("{ a: 1 }".into()), ValueType::Document),
            Bson::Document(doc! { "a": 1 })
        );
        assert_eq!(
            convert(&Bson::Document(doc! { "a": 1 }), ValueType::String),
            Bson::String("{ a: 1 }".into())
        );
        assert_eq!(convert(&Bson::Boolean(true), ValueType::Boolean), Bson::Boolean(true));
        assert_eq!(ValueType::of(&convert(&Bson::Int32(1), ValueType::ObjectId)), ValueType::ObjectId);
        assert_eq!(ValueType::of(&convert(&Bson::Int32(1), ValueType::Date)), ValueType::Date);
        assert_eq!(
            convert(&Bson::String("2024-03-01".into()), ValueType::Date),
            Bson::DateTime(DateTime::from_millis(1_709_251_200_000))
        );
    }

    #[test]
    fn changes_values_at_a_path() {
        let mut root = Bson::Document(order());
        assert_eq!(value_at(&root, &path(&["customer", "tags", "1"])), Some(&Bson::String("b".into())));
        assert_eq!(value_at(&root, &path(&["customer", "none"])), None);
        assert!(set_value(&mut root, &path(&["customer", "tags", "1"]), Bson::Int32(9)));
        assert!(set_value(&mut root, &path(&["customer", "city"]), Bson::String("Bandung".into())));
        assert!(set_value(&mut root, &path(&["extra"]), Bson::Boolean(true)));
        assert!(!set_value(&mut root, &path(&["customer", "tags", "5"]), Bson::Int32(9)));
        assert!(!set_value(&mut root, &path(&["status", "x"]), Bson::Int32(9)));
        assert!(remove_value(&mut root, &path(&["customer", "tags", "0"])));
        assert!(remove_value(&mut root, &path(&["qty"])));
        assert!(!remove_value(&mut root, &path(&["qty"])));
        assert_eq!(
            root,
            Bson::Document(doc! {
                "_id": 7,
                "status": "PAID",
                "total": 29.25,
                "customer": { "name": "Ana", "tags": [9], "city": "Bandung" },
                "note": Bson::Null,
                "extra": true,
            })
        );
    }

    #[test]
    fn renames_a_field_at_the_same_position() {
        let mut root = Bson::Document(order());
        assert_eq!(rename_key(&mut root, &path(&["total"]), "amount").unwrap(), path(&["amount"]));
        assert_eq!(
            rename_key(&mut root, &path(&["customer", "name"]), "fullName").unwrap(),
            path(&["customer", "fullName"])
        );
        let Bson::Document(fields) = &root else { panic!() };
        let keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        assert_eq!(keys, ["_id", "status", "amount", "qty", "customer", "note"]);
        assert_eq!(fields.get_document("customer").unwrap().keys().next().unwrap(), "fullName");
        assert!(rename_key(&mut root, &path(&["status"]), "qty").unwrap_err().contains("already"));
        assert!(rename_key(&mut root, &path(&["status"]), "").is_err());
        assert!(rename_key(&mut root, &path(&["status"]), "a.b").is_err());
        assert!(rename_key(&mut root, &path(&["status"]), "$set").is_err());
        assert!(rename_key(&mut root, &path(&["customer", "tags", "0"]), "x").is_err());
        assert_eq!(rename_key(&mut root, &path(&["status"]), "status").unwrap(), path(&["status"]));
    }

    #[test]
    fn adds_a_field_or_a_list_item() {
        let mut root = Bson::Document(order());
        assert_eq!(add_child(&mut root, &[]).unwrap(), path(&["newField"]));
        assert_eq!(add_child(&mut root, &[]).unwrap(), path(&["newField2"]));
        assert_eq!(
            add_child(&mut root, &path(&["customer", "tags"])).unwrap(),
            path(&["customer", "tags", "2"])
        );
        assert_eq!(add_child(&mut root, &path(&["status"])), None);
        assert_eq!(value_at(&root, &path(&["newField2"])), Some(&Bson::Null));
        assert_eq!(value_at(&root, &path(&["customer", "tags", "2"])), Some(&Bson::Null));
    }

    #[test]
    fn builds_the_update_of_a_document() {
        let original = order();
        assert_eq!(document_update(&original, &original).unwrap(), None);
        let mut draft = original.clone();
        draft.insert("status", "SHIPPED");
        draft.get_document_mut("customer").unwrap().insert("name", "Budi");
        draft.remove("qty");
        draft.insert("extra", 1);
        assert_eq!(changed_fields(&original, &draft), ["status", "customer", "extra", "qty"]);
        let plan = document_update(&original, &draft).unwrap().unwrap();
        assert_eq!(
            plan.filter,
            doc! {
                "_id": 7,
                "status": { "$eq": "PAID" },
                "customer": { "$eq": { "name": "Ana", "tags": ["a", "b"] } },
                "extra": { "$exists": false },
                "qty": { "$eq": 3 },
            }
        );
        assert_eq!(
            plan.update,
            doc! {
                "$set": {
                    "status": "SHIPPED",
                    "customer": { "name": "Budi", "tags": ["a", "b"] },
                    "extra": 1,
                },
                "$unset": { "qty": "" },
            }
        );
    }

    #[test]
    fn refuses_an_update_that_mongodb_cannot_apply() {
        let original = order();
        let mut draft = original.clone();
        draft.insert("_id", 8);
        assert!(document_update(&original, &draft).unwrap_err().contains("_id"));
        let mut draft = original.clone();
        draft.remove("_id");
        assert!(document_update(&original, &draft).is_err());
        assert!(document_update(&doc! { "a": 1 }, &doc! { "a": 2 }).unwrap_err().contains("no _id"));
        let dotted = doc! { "_id": 1, "a.b": 1 };
        let mut draft = dotted.clone();
        draft.insert("a.b", 2);
        assert!(document_update(&dotted, &draft).unwrap_err().contains("a.b"));
        let mut draft = dotted.clone();
        draft.insert("c", 2);
        assert!(document_update(&dotted, &draft).unwrap().is_some());
    }

    #[test]
    fn writes_a_sql_literal() {
        assert_eq!(sql_literal("PAID"), "'PAID'");
        assert_eq!(sql_literal("O'Neil"), "'O''Neil'");
        assert_eq!(sql_literal("a\\b'c"), "E'a\\\\b''c'");
        assert_eq!(sql_literal(""), "''");
    }

    #[test]
    fn builds_the_update_of_a_record() {
        let columns = path(&["id", "region", "status", "note"]);
        let keys = path(&["id", "region"]);
        let original = vec![Some("7".to_string()), Some("ID".to_string()), Some("OPEN".to_string()), None];
        assert_eq!(row_update("t", &columns, &keys, &original, &original).unwrap(), None);
        let mut draft = original.clone();
        draft[2] = Some("PA'ID".to_string());
        draft[3] = Some(String::new());
        assert_eq!(changed_cells(&original, &draft), [2, 3]);
        assert_eq!(
            row_update("\"shop\".\"orders\"", &columns, &keys, &original, &draft).unwrap().unwrap(),
            "UPDATE \"shop\".\"orders\" SET \"status\" = 'PA''ID', \"note\" = '' WHERE \"id\" = '7' AND \"region\" = 'ID' RETURNING *"
        );
        let mut draft = original.clone();
        draft[0] = Some("8".to_string());
        draft[2] = None;
        assert_eq!(
            row_update("orders", &columns, &keys, &original, &draft).unwrap().unwrap(),
            "UPDATE orders SET \"id\" = '8', \"status\" = NULL WHERE \"id\" = '7' AND \"region\" = 'ID' RETURNING *"
        );
        assert!(row_update("t", &columns, &[], &original, &draft).unwrap_err().contains("no primary key"));
        assert!(
            row_update("t", &columns, &path(&["code"]), &original, &draft)
                .unwrap_err()
                .contains("code")
        );
        assert!(
            row_update("t", &columns, &path(&["note"]), &original, &draft)
                .unwrap_err()
                .contains("note")
        );
    }

    #[test]
    fn finds_the_table_of_a_select_statement() {
        let table = |sql: &str| single_table(sql);
        assert_eq!(table("SELECT * FROM \"public\".\"orders\" LIMIT 200;").unwrap(), "\"public\".\"orders\"");
        assert_eq!(table("select * from orders").unwrap(), "orders");
        assert_eq!(table("select *\nfrom shop.Orders\nwhere total > 5 order by id, total desc limit 5 offset 2;;").unwrap(), "shop.Orders");
        assert_eq!(
            table("-- first rows\nSELECT * /* all */ FROM \"my \"\"table\" WHERE note = 'a; b' AND id IN (SELECT id FROM other GROUP BY id)").unwrap(),
            "\"my \"\"table\""
        );
        assert_eq!(table("select * from orders for update").unwrap(), "orders");
        for sql in [
            "",
            "select id, total from orders",
            "select * from orders o",
            "select * from orders, customers",
            "select * from orders join customers on true",
            "select * from orders where id = 1 union select * from archive",
            "select * from orders where id = 1 group by id",
            "select * from (select 1) x",
            "select * from generate_series(1, 3)",
            "select * from only orders",
            "select * from a.b.c",
            "select * from orders; select * from customers",
            "update orders set total = 1",
            "select * from orders where note = $$text$$",
            "select * from orders where note = 'open",
            "select * from orders where (id = 1",
            "select * from orders where note = E'a\\'b'",
            "select distinct * from orders",
            "with x as (select 1) select * from x",
        ] {
            assert_eq!(table(sql), None, "{sql}");
        }
    }
}
