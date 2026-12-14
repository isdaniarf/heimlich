use std::collections::HashSet;

use super::{Namespace, ObjectKind};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableName {
    pub schema: Option<String>,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Word(String),
    Quoted(String),
    Text,
    Symbol(char),
}

const SOURCE_WORDS: [&str; 5] = ["from", "join", "update", "into", "table"];
const CALL_SOURCES: [&str; 2] = ["from", "join"];
const SKIPPED_WORDS: [&str; 5] = ["only", "if", "not", "exists", "lateral"];
const SUBQUERY_WORDS: [&str; 3] = ["select", "with", "values"];
const NOT_TABLES: [&str; 24] = [
    "select",
    "set",
    "of",
    "nowait",
    "skip",
    "values",
    "where",
    "on",
    "using",
    "as",
    "with",
    "default",
    "group",
    "order",
    "limit",
    "returning",
    "union",
    "case",
    "null",
    "strict",
    "temp",
    "temporary",
    "unlogged",
    "stdin",
];

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

fn scan(sql: &str) -> Vec<(Token, usize)> {
    let chars: Vec<(usize, char)> = sql.char_indices().collect();
    let offset = |index: usize| chars.get(index).map_or(sql.len(), |(offset, _)| *offset);
    let at = |index: usize| chars.get(index).map(|(_, c)| *c);
    let mut tokens: Vec<(Token, usize)> = Vec::new();
    let mut index = 0;
    while let Some(c) = at(index) {
        if c.is_whitespace() {
            index += 1;
        } else if c == '-' && at(index + 1) == Some('-') {
            while at(index).is_some_and(|c| c != '\n') {
                index += 1;
            }
        } else if c == '/' && at(index + 1) == Some('*') {
            index += 2;
            while at(index).is_some() && !(at(index) == Some('*') && at(index + 1) == Some('/')) {
                index += 1;
            }
            index += 2;
        } else if c == '\'' || c == '"' {
            let escapes = c == '\''
                && matches!(tokens.last(), Some((Token::Word(word), end)) if word == "e" && *end == offset(index));
            if escapes {
                tokens.pop();
            }
            let mut text = String::new();
            index += 1;
            loop {
                match at(index) {
                    None => return tokens,
                    Some(other) if other == c => {
                        if at(index + 1) == Some(c) {
                            text.push(c);
                            index += 2;
                        } else {
                            index += 1;
                            break;
                        }
                    }
                    Some('\\') if escapes => index += 2,
                    Some(other) => {
                        text.push(other);
                        index += 1;
                    }
                }
            }
            let token = if c == '"' { Token::Quoted(text) } else { Token::Text };
            tokens.push((token, offset(index)));
        } else if c == '$' {
            let mut close = index + 1;
            while at(close).is_some_and(|c| c.is_alphanumeric() || c == '_') {
                close += 1;
            }
            if at(close) != Some('$') {
                tokens.push((Token::Text, offset(close)));
                index = close;
                continue;
            }
            let delimiter: String = chars[index..=close].iter().map(|(_, c)| *c).collect();
            let body = offset(close + 1);
            let Some(found) = sql[body..].find(&delimiter) else {
                return tokens;
            };
            let end = body + found + delimiter.len();
            tokens.push((Token::Text, end));
            index = chars.partition_point(|(offset, _)| *offset < end);
        } else if is_word_char(c) {
            let start = index;
            while at(index).is_some_and(is_word_char) {
                index += 1;
            }
            let word = sql[offset(start)..offset(index)].to_lowercase();
            tokens.push((Token::Word(word), offset(index)));
        } else {
            index += 1;
            tokens.push((Token::Symbol(c), offset(index)));
        }
    }
    tokens
}

fn word_is(token: Option<&Token>, expected: &str) -> bool {
    matches!(token, Some(Token::Word(word)) if word == expected)
}

fn part(token: Option<&Token>) -> Option<&str> {
    match token {
        Some(Token::Quoted(name)) => Some(name),
        Some(Token::Word(word)) if !NOT_TABLES.contains(&word.as_str()) => Some(word),
        _ => None,
    }
}

fn common_table_names(tokens: &[Token]) -> HashSet<&str> {
    let mut names = HashSet::new();
    for index in 0..tokens.len() {
        let Some(name) = part(tokens.get(index)) else {
            continue;
        };
        if !word_is(tokens.get(index + 1), "as") {
            continue;
        }
        let mut next = index + 2;
        if word_is(tokens.get(next), "not") {
            next += 1;
        }
        if word_is(tokens.get(next), "materialized") {
            next += 1;
        }
        if tokens.get(next) == Some(&Token::Symbol('(')) {
            names.insert(name);
        }
    }
    names
}

fn table_in(tokens: &[Token]) -> Option<TableName> {
    let common = common_table_names(tokens);
    let mut in_query = vec![true];
    for (index, token) in tokens.iter().enumerate() {
        match token {
            Token::Symbol('(') => {
                let subquery = matches!(tokens.get(index + 1), Some(Token::Word(word)) if SUBQUERY_WORDS.contains(&word.as_str()));
                in_query.push(subquery);
            }
            Token::Symbol(')') if in_query.len() > 1 => {
                in_query.pop();
            }
            Token::Word(word) if SOURCE_WORDS.contains(&word.as_str()) => {
                let previous = index.checked_sub(1).and_then(|previous| tokens.get(previous));
                let in_call = in_query.last() == Some(&false);
                if word == "from" && (in_call || word_is(previous, "distinct")) {
                    continue;
                }
                let mut next = index + 1;
                while matches!(tokens.get(next), Some(Token::Word(word)) if SKIPPED_WORDS.contains(&word.as_str())) {
                    next += 1;
                }
                let Some(first) = part(tokens.get(next)) else {
                    continue;
                };
                let mut parts = vec![first];
                while tokens.get(next + 1) == Some(&Token::Symbol('.')) {
                    let Some(more) = part(tokens.get(next + 2)) else {
                        break;
                    };
                    parts.push(more);
                    next += 2;
                }
                let is_call = tokens.get(next + 1) == Some(&Token::Symbol('('));
                if is_call && CALL_SOURCES.contains(&word.as_str()) {
                    continue;
                }
                if parts.len() == 1 && common.contains(parts[0]) {
                    continue;
                }
                let name = parts.pop()?.to_string();
                let schema = parts.pop().map(str::to_string);
                return Some(TableName { schema, name });
            }
            _ => {}
        }
    }
    None
}

pub fn table_at(sql: &str, cursor: usize) -> Option<TableName> {
    let mut statements: Vec<(Vec<Token>, usize)> = Vec::new();
    let mut current = Vec::new();
    for (token, end) in scan(sql) {
        if token == Token::Symbol(';') {
            statements.push((std::mem::take(&mut current), end));
        } else {
            current.push(token);
        }
    }
    statements.push((current, usize::MAX));
    let at_cursor = statements
        .iter()
        .position(|(_, end)| *end >= cursor)
        .unwrap_or(statements.len() - 1);
    let before = (0..=at_cursor).rev();
    let after = at_cursor + 1..statements.len();
    before
        .chain(after)
        .find_map(|index| table_in(&statements[index].0))
}

pub fn last_statement(sql: &str) -> Option<&str> {
    let mut last = None;
    let mut start = 0;
    let mut end = None;
    for (token, token_end) in scan(sql) {
        if token == Token::Symbol(';') {
            last = end.take().map(|end| (start, end)).or(last);
            start = token_end;
        } else {
            end = Some(token_end);
        }
    }
    let (start, end) = end.map(|end| (start, end)).or(last)?;
    Some(sql[start..end].trim())
}

pub fn only_schema_of(namespaces: &[Namespace], name: &str) -> Option<String> {
    let mut schemas = namespaces.iter().filter(|namespace| {
        namespace.objects.as_ref().is_some_and(|objects| {
            objects
                .iter()
                .any(|object| object.name == name && object.kind != ObjectKind::Collection)
        })
    });
    let first = schemas.next()?;
    schemas.next().is_none().then(|| first.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::DbObject;

    fn table(schema: Option<&str>, name: &str) -> Option<TableName> {
        Some(TableName {
            schema: schema.map(str::to_string),
            name: name.to_string(),
        })
    }

    fn first(sql: &str) -> Option<TableName> {
        table_at(sql, 0)
    }

    #[test]
    fn finds_the_table_of_a_statement() {
        assert_eq!(first("SELECT * FROM \"public\".\"orders\" LIMIT 200;"), table(Some("public"), "orders"));
        assert_eq!(first("select id, total from Orders o where o.total > 5"), table(None, "orders"));
        assert_eq!(first("select * from shop.\"Order Items\""), table(Some("shop"), "Order Items"));
        assert_eq!(first("select * from app.shop.orders"), table(Some("shop"), "orders"));
        assert_eq!(first("select * from only orders"), table(None, "orders"));
        assert_eq!(first("update orders set total = 1 where id = 2"), table(None, "orders"));
        assert_eq!(first("insert into audit.log (id, note) values (1, 'from x')"), table(Some("audit"), "log"));
        assert_eq!(first("delete from orders where id = 1"), table(None, "orders"));
        assert_eq!(first("alter table if exists only orders add column note text"), table(None, "orders"));
        assert_eq!(first("create table if not exists shop.items (id int)"), table(Some("shop"), "items"));
        assert_eq!(first("truncate table orders"), table(None, "orders"));
        assert_eq!(first("select * from \"we\"\"ird\""), table(None, "we\"ird"));
    }

    #[test]
    fn ignores_text_that_is_not_a_table() {
        assert_eq!(
            first("-- from comments\nselect /* from hidden */ 'from text', E'it\\'s from x' from orders"),
            table(None, "orders")
        );
        assert_eq!(first("select $$ from body $$, $tag$ from other $tag$ from orders"), table(None, "orders"));
        assert_eq!(first("select * from orders where id = $1"), table(None, "orders"));
        assert_eq!(first("select extract(epoch from created_at), trim(both from note) from orders"), table(None, "orders"));
        assert_eq!(first("select a is distinct from b from orders"), table(None, "orders"));
        assert_eq!(first("select * from generate_series(1, 3) n join orders on true"), table(None, "orders"));
        assert_eq!(first("select * from (select * from orders) recent"), table(None, "orders"));
        assert_eq!(first("select * from lateral (select 1) one, orders"), None);
        assert_eq!(
            first("with recent as (select * from orders), total as materialized (select 1) select * from recent, total"),
            table(None, "orders")
        );
        assert_eq!(first("with recent as (select 1) select * from recent"), None);
        assert_eq!(
            first("insert into orders (id) values (1) on conflict (id) do update set total = 2"),
            table(None, "orders")
        );
        assert_eq!(first("select 1 for update"), None);
        assert_eq!(first("select 1 for update of orders"), None);
        assert_eq!(first("select now()"), None);
        assert_eq!(first("select 'open text from orders"), None);
        assert_eq!(first(""), None);
    }

    #[test]
    fn finds_the_last_statement() {
        assert_eq!(last_statement("select 1"), Some("select 1"));
        assert_eq!(last_statement("  select 1 ;\n"), Some("select 1"));
        assert_eq!(last_statement("set x = 1;\nselect * from orders;;\n-- done\n"), Some("select * from orders"));
        assert_eq!(last_statement("select ';' as a; select $$;$$ as b"), Some("select $$;$$ as b"));
        assert_eq!(last_statement("select 1; /* a; b */ select 'x;y'"), Some("/* a; b */ select 'x;y'"));
        assert_eq!(last_statement(" ; -- nothing\n"), None);
        assert_eq!(last_statement(""), None);
    }

    #[test]
    fn uses_the_statement_at_the_cursor() {
        let sql = "select * from customers;\nselect * from orders;\n\nselect 1;";
        let offset = |text: &str| sql.find(text).unwrap();
        assert_eq!(table_at(sql, 0), table(None, "customers"));
        assert_eq!(table_at(sql, offset(";")), table(None, "customers"));
        assert_eq!(table_at(sql, offset(";") + 1), table(None, "customers"));
        assert_eq!(table_at(sql, offset("select * from orders")), table(None, "orders"));
        assert_eq!(table_at(sql, offset("orders") + 3), table(None, "orders"));
        assert_eq!(table_at(sql, offset("select 1")), table(None, "orders"));
        assert_eq!(table_at(sql, sql.len() + 50), table(None, "orders"));
        assert_eq!(table_at("select 1;\nselect * from orders", 3), table(None, "orders"));
    }

    #[test]
    fn finds_the_only_schema_of_a_table() {
        let schema = |name: &str, objects: Option<&[&str]>| Namespace {
            name: name.to_string(),
            objects: objects.map(|objects| {
                objects
                    .iter()
                    .map(|name| DbObject {
                        name: name.to_string(),
                        kind: ObjectKind::Table,
                    })
                    .collect()
            }),
        };
        let namespaces = [
            schema("audit", Some(&["log", "orders"])),
            schema("public", Some(&["customers", "orders"])),
            schema("later", None),
        ];
        assert_eq!(only_schema_of(&namespaces, "customers").as_deref(), Some("public"));
        assert_eq!(only_schema_of(&namespaces, "log").as_deref(), Some("audit"));
        assert_eq!(only_schema_of(&namespaces, "orders"), None);
        assert_eq!(only_schema_of(&namespaces, "missing"), None);
        assert_eq!(only_schema_of(&[], "orders"), None);
    }
}
