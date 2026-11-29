use mongodb::bson::{Bson, Document};

pub fn parse_document(text: &str) -> Result<Document, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(Document::new());
    }
    match parse_value(text)? {
        Bson::Document(document) => Ok(document),
        _ => Err("The query must be a document, for example { status: \"ACTIVE\" }.".into()),
    }
}

pub fn parse_value(text: &str) -> Result<Bson, String> {
    let json = expand_helpers(text.trim())?;
    let value: serde_json::Value =
        json5::from_str(&json).map_err(|error| format!("The query is not valid: {error}"))?;
    Bson::try_from(value).map_err(|error| format!("The query is not valid: {error}"))
}

const PIPELINE_HELP: &str =
    "The pipeline must be a list of stages, for example [ { $match: { status: \"PAID\" } } ].";

pub fn parse_pipeline(text: &str) -> Result<Vec<Document>, String> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let stages = match parse_value(text)? {
        Bson::Array(stages) => stages,
        Bson::Document(stage) => return Ok(vec![stage]),
        _ => return Err(PIPELINE_HELP.into()),
    };
    stages
        .into_iter()
        .map(|stage| match stage {
            Bson::Document(stage) => Ok(stage),
            _ => Err(PIPELINE_HELP.to_string()),
        })
        .collect()
}

fn is_plain_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(is_identifier_start) && chars.all(is_identifier_part)
}

pub fn shell_text(value: &Bson) -> String {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_default();
    match value {
        Bson::Document(fields) if fields.is_empty() => "{}".into(),
        Bson::Document(fields) => {
            let parts: Vec<String> = fields
                .iter()
                .map(|(key, value)| {
                    let key = if is_plain_key(key) { key.clone() } else { quoted(key) };
                    format!("{key}: {}", shell_text(value))
                })
                .collect();
            format!("{{ {} }}", parts.join(", "))
        }
        Bson::Array(items) => {
            let parts: Vec<String> = items.iter().map(shell_text).collect();
            format!("[{}]", parts.join(", "))
        }
        Bson::String(text) => quoted(text),
        Bson::Int32(number) => number.to_string(),
        Bson::Int64(number) => format!("NumberLong(\"{number}\")"),
        Bson::Double(number) if number.is_finite() => {
            let text = number.to_string();
            if text.contains(['.', 'e', 'E']) {
                text
            } else {
                format!("{text}.0")
            }
        }
        Bson::Decimal128(number) => format!("NumberDecimal(\"{number}\")"),
        Bson::Boolean(flag) => flag.to_string(),
        Bson::Null => "null".into(),
        Bson::ObjectId(id) => format!("ObjectId(\"{}\")", id.to_hex()),
        Bson::DateTime(date) => match date.try_to_rfc3339_string() {
            Ok(text) => format!("ISODate(\"{text}\")"),
            Err(_) => canonical_json(value),
        },
        other => canonical_json(other),
    }
}

fn canonical_json(value: &Bson) -> String {
    serde_json::to_string(&value.clone().into_canonical_extjson()).unwrap_or_default()
}

pub fn regex_end(chars: &[char], start: usize) -> Option<usize> {
    let mut index = start + 1;
    let mut in_class = false;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 1,
            '\n' => return None,
            '[' => in_class = true,
            ']' => in_class = false,
            '/' if !in_class => {
                let mut end = index + 1;
                while end < chars.len() && chars[end].is_ascii_alphabetic() {
                    end += 1;
                }
                return Some(end);
            }
            _ => {}
        }
        index += 1;
    }
    None
}

pub fn starts_regex(chars: &[char], index: usize, previous: Option<char>) -> bool {
    chars[index] == '/'
        && !matches!(chars.get(index + 1), Some('/') | Some('*') | None)
        && matches!(previous, None | Some(':') | Some(',') | Some('[') | Some('('))
}

fn regex_json(chars: &[char], start: usize, end: usize) -> String {
    let close = (start + 1..end)
        .rev()
        .find(|&index| chars[index] == '/')
        .unwrap_or(end);
    let pattern: String = chars[start + 1..close].iter().collect();
    let options: String = chars[close + 1..end].iter().collect();
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_default();
    format!(
        "{{\"$regularExpression\":{{\"pattern\":{},\"options\":{}}}}}",
        quoted(&pattern),
        quoted(&options)
    )
}

fn is_identifier_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '$'
}

fn is_identifier_part(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn skip_whitespace(chars: &[char], mut index: usize) -> usize {
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    index
}

fn string_end(chars: &[char], start: usize) -> Result<usize, String> {
    let quote = chars[start];
    let mut index = start + 1;
    while index < chars.len() {
        match chars[index] {
            '\\' => index += 2,
            c if c == quote => return Ok(index + 1),
            _ => index += 1,
        }
    }
    Err("The query has a string that is not closed.".into())
}

fn read_argument(chars: &[char], open: usize) -> Result<(Option<String>, usize), String> {
    let start = skip_whitespace(chars, open + 1);
    let Some(&first) = chars.get(start) else {
        return Err("The query has a function call that is not closed.".into());
    };
    if first == ')' {
        return Ok((None, start + 1));
    }
    if first == '"' || first == '\'' {
        let end = string_end(chars, start)?;
        let content: String = chars[start + 1..end - 1].iter().collect();
        let close = skip_whitespace(chars, end);
        if chars.get(close) != Some(&')') {
            return Err("The query has a function call that is not closed.".into());
        }
        return Ok((Some(content), close + 1));
    }
    let Some(length) = chars[start..].iter().position(|&c| c == ')') else {
        return Err("The query has a function call that is not closed.".into());
    };
    let content: String = chars[start..start + length].iter().collect();
    Ok((Some(content.trim().to_string()), start + length + 1))
}

pub fn normalize_date(text: &str) -> String {
    let text = text.trim();
    let has_time = text.contains('T');
    let has_zone = text.ends_with('Z')
        || text
            .rsplit_once('T')
            .is_some_and(|(_, time)| time.contains('+') || time.contains('-'));
    match (has_time, has_zone) {
        (false, _) => format!("{text}T00:00:00Z"),
        (true, false) => format!("{text}Z"),
        (true, true) => text.to_string(),
    }
}

fn helper_json(name: &str, argument: Option<String>) -> Result<Option<String>, String> {
    let quoted = |text: &str| serde_json::to_string(text).unwrap_or_default();
    let required = |argument: Option<String>| {
        argument.ok_or_else(|| format!("{name}() needs a value."))
    };
    let json = match name {
        "ObjectId" => format!("{{\"$oid\":{}}}", quoted(&required(argument)?)),
        "ISODate" | "Date" => match argument {
            Some(text) => format!("{{\"$date\":{}}}", quoted(&normalize_date(&text))),
            None => {
                let now = mongodb::bson::DateTime::now().timestamp_millis();
                format!("{{\"$date\":{{\"$numberLong\":\"{now}\"}}}}")
            }
        },
        "NumberLong" => format!("{{\"$numberLong\":{}}}", quoted(&required(argument)?)),
        "NumberInt" => format!("{{\"$numberInt\":{}}}", quoted(&required(argument)?)),
        "NumberDecimal" => format!("{{\"$numberDecimal\":{}}}", quoted(&required(argument)?)),
        "UUID" => format!("{{\"$uuid\":{}}}", quoted(&required(argument)?)),
        _ => return Ok(None),
    };
    Ok(Some(json))
}

fn expand_helpers(text: &str) -> Result<String, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    let mut previous: Option<char> = None;
    while index < chars.len() {
        let c = chars[index];
        if c == '"' || c == '\'' {
            let end = string_end(&chars, index)?.min(chars.len());
            output.extend(&chars[index..end]);
            index = end;
            previous = Some(c);
            continue;
        }
        if starts_regex(&chars, index, previous)
            && let Some(end) = regex_end(&chars, index)
        {
            output.push_str(&regex_json(&chars, index, end));
            index = end;
            previous = Some('}');
            continue;
        }
        if !is_identifier_start(c) {
            output.push(c);
            index += 1;
            if !c.is_whitespace() {
                previous = Some(c);
            }
            continue;
        }
        previous = Some(c);
        let mut end = index;
        while end < chars.len() && is_identifier_part(chars[end]) {
            end += 1;
        }
        let word: String = chars[index..end].iter().collect();
        let next = skip_whitespace(&chars, end);
        if word == "new" && next > end && chars.get(next).is_some_and(|&c| is_identifier_start(c)) {
            index = next;
            continue;
        }
        if chars.get(next) == Some(&'(') {
            let (argument, after) = read_argument(&chars, next)?;
            if let Some(json) = helper_json(&word, argument)? {
                output.push_str(&json);
                index = after;
                continue;
            }
        }
        output.push_str(&word);
        index = end;
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{Bson, doc, oid::ObjectId};

    #[test]
    fn empty_text_is_an_empty_document() {
        assert_eq!(parse_document("   ").unwrap(), doc! {});
    }

    #[test]
    fn accepts_strict_json() {
        let document = parse_document(r#"{"status": "ACTIVE", "retries": {"$gt": 2}}"#).unwrap();
        assert_eq!(document, doc! {"status": "ACTIVE", "retries": {"$gt": 2}});
    }

    #[test]
    fn accepts_shell_style_keys_and_quotes() {
        let document = parse_document("{ status: 'ACTIVE', retries: { $gt: 2 }, }").unwrap();
        assert_eq!(document, doc! {"status": "ACTIVE", "retries": {"$gt": 2}});
    }

    #[test]
    fn expands_object_id() {
        let document = parse_document(r#"{ _id: ObjectId("65f0c0a1b2c3d4e5f6a7b8c9") }"#).unwrap();
        let expected = ObjectId::parse_str("65f0c0a1b2c3d4e5f6a7b8c9").unwrap();
        assert_eq!(document, doc! {"_id": expected});
    }

    #[test]
    fn expands_dates() {
        let document = parse_document(
            r#"{ a: ISODate("2024-03-01"), b: new Date("2024-03-01T10:20:30"), c: ISODate("2024-03-01T10:20:30+07:00") }"#,
        )
        .unwrap();
        let millis = |key: &str| document.get_datetime(key).unwrap().timestamp_millis();
        assert_eq!(millis("a"), 1_709_251_200_000);
        assert_eq!(millis("b"), 1_709_288_430_000);
        assert_eq!(millis("c"), 1_709_263_230_000);
    }

    #[test]
    fn expands_number_helpers() {
        let document = parse_document("{ a: NumberLong(5), b: NumberInt('7'), c: NumberLong(\"9007199254740993\") }").unwrap();
        assert_eq!(document.get("a"), Some(&Bson::Int64(5)));
        assert_eq!(document.get("b"), Some(&Bson::Int32(7)));
        assert_eq!(document.get("c"), Some(&Bson::Int64(9_007_199_254_740_993)));
    }

    #[test]
    fn leaves_helper_names_inside_strings_alone() {
        let document = parse_document(r#"{ note: "ObjectId(\"x\") and new Date()", new: 1 }"#).unwrap();
        assert_eq!(document, doc! {"note": "ObjectId(\"x\") and new Date()", "new": 1});
    }

    #[test]
    fn expands_regex_literals() {
        let document = parse_document(r#"{ name: /^ab\/c[/]d/i, tags: [/x/, "a/b/c"], ratio: 4 }"#).unwrap();
        let regex = |pattern: &str, options: &str| {
            Bson::RegularExpression(mongodb::bson::Regex {
                pattern: pattern.to_string(),
                options: options.to_string(),
            })
        };
        assert_eq!(document.get("name"), Some(&regex(r"^ab\/c[/]d", "i")));
        assert_eq!(
            document.get_array("tags").unwrap(),
            &vec![regex("x", ""), Bson::String("a/b/c".into())]
        );
        assert_eq!(document.get("ratio"), Some(&Bson::Int32(4)));
    }

    #[test]
    fn parses_values_that_are_not_documents() {
        assert_eq!(parse_value("'status'").unwrap(), Bson::String("status".into()));
        assert_eq!(parse_value("25").unwrap(), Bson::Int32(25));
        assert_eq!(
            parse_value("[{ a: 1 }, { b: ObjectId('65f0c0a1b2c3d4e5f6a7b8c9') }]")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn accepts_extended_json() {
        let document = parse_document(r#"{ "_id": { "$oid": "65f0c0a1b2c3d4e5f6a7b8c9" } }"#).unwrap();
        assert!(matches!(document.get("_id"), Some(Bson::ObjectId(_))));
    }

    #[test]
    fn parses_a_pipeline() {
        assert_eq!(parse_pipeline("  ").unwrap(), Vec::<Document>::new());
        assert_eq!(
            parse_pipeline("[\n  { $match: { status: 'PAID' } },\n  { $sort: { total: -1 } },\n]").unwrap(),
            vec![doc! { "$match": { "status": "PAID" } }, doc! { "$sort": { "total": -1 } }]
        );
        assert_eq!(parse_pipeline("{ $count: 'n' }").unwrap(), vec![doc! { "$count": "n" }]);
        assert!(parse_pipeline("[1, 2]").unwrap_err().contains("list of stages"));
        assert!(parse_pipeline("5").unwrap_err().contains("list of stages"));
        assert!(parse_pipeline("[ { $match: ").is_err());
    }

    #[test]
    fn writes_a_value_in_shell_syntax_and_reads_it_again() {
        let id = ObjectId::parse_str("65f0c0a1b2c3d4e5f6a7b8c9").unwrap();
        let date = mongodb::bson::DateTime::from_millis(1_709_288_430_000);
        let value = Bson::Document(doc! {
            "_id": id,
            "status": "PA\"ID",
            "my key": 1,
            "big": 9_007_199_254_740_993_i64,
            "small": 5_i64,
            "ratio": 2.0,
            "price": 1.25,
            "on": true,
            "none": Bson::Null,
            "at": date,
            "tags": ["a", { "$b": [] }],
            "empty": {},
            "pattern": Bson::RegularExpression(mongodb::bson::Regex {
                pattern: "^a".into(),
                options: "i".into(),
            }),
            "exact": "1.50".parse::<mongodb::bson::Decimal128>().unwrap(),
        });
        let text = shell_text(&value);
        assert!(text.starts_with(
            r#"{ _id: ObjectId("65f0c0a1b2c3d4e5f6a7b8c9"), status: "PA\"ID", "my key": 1, big: NumberLong("9007199254740993"), small: NumberLong("5"), ratio: 2.0, price: 1.25, on: true, none: null, at: ISODate("2024-03-01T10:20:30Z"), tags: ["a", { $b: [] }], empty: {}, "#
        ));
        assert_eq!(parse_value(&text).unwrap(), value);
        assert_eq!(shell_text(&Bson::Double(1e21)), "1000000000000000000000.0");
        assert_eq!(parse_value("1000000000000000000000.0").unwrap(), Bson::Double(1e21));
    }

    #[test]
    fn rejects_text_that_is_not_a_document() {
        assert!(parse_document("[1, 2]").is_err());
        assert!(parse_document("{ a: ").is_err());
        assert!(parse_document("{ a: 'open }").is_err());
        assert!(parse_document("{ _id: ObjectId() }").is_err());
        assert!(parse_document("{ _id: ObjectId(\"zz\") }").is_err());
    }
}
