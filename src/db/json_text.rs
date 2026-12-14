use serde::de::IgnoredAny;

const INDENT: &str = "  ";
const JSON_STARTS: [char; 3] = ['{', '[', '"'];

pub fn is_json(text: &str) -> bool {
    serde_json::from_str::<IgnoredAny>(text).is_ok()
}

pub fn looks_like_json(text: &str) -> bool {
    text.starts_with(JSON_STARTS) && is_json(text)
}

pub fn json_string(text: &str) -> String {
    serde_json::Value::from(text).to_string()
}

fn new_line(output: &mut String, level: usize) {
    output.push('\n');
    for _ in 0..level {
        output.push_str(INDENT);
    }
}

pub fn indent_valid_json(text: &str) -> String {
    let mut output = String::with_capacity(text.len() * 2);
    let mut level = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                output.push(c);
                let mut escaped = false;
                for c in chars.by_ref() {
                    output.push(c);
                    if escaped {
                        escaped = false;
                    } else if c == '\\' {
                        escaped = true;
                    } else if c == '"' {
                        break;
                    }
                }
            }
            '{' | '[' => {
                output.push(c);
                while chars.next_if(char::is_ascii_whitespace).is_some() {}
                if let Some(close) = chars.next_if(|next| matches!(next, '}' | ']')) {
                    output.push(close);
                } else {
                    level += 1;
                    new_line(&mut output, level);
                }
            }
            '}' | ']' => {
                level = level.saturating_sub(1);
                new_line(&mut output, level);
                output.push(c);
            }
            ',' => {
                output.push(c);
                new_line(&mut output, level);
            }
            ':' => output.push_str(": "),
            c if c.is_ascii_whitespace() => {}
            c => output.push(c),
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_text_that_looks_like_json() {
        assert!(looks_like_json(r#"{"key": "PHONE_NUMBER"}"#));
        assert!(looks_like_json("[1, 2]"));
        assert!(looks_like_json(r#""text""#));
        assert!(looks_like_json("{}"));
        assert!(!looks_like_json("{a,b}"));
        assert!(!looks_like_json(r#"{"a b",c}"#));
        assert!(!looks_like_json("[1,5)"));
        assert!(!looks_like_json("12"));
        assert!(!looks_like_json("true"));
        assert!(!looks_like_json(""));
        assert!(is_json("12"));
        assert!(is_json("null"));
        assert!(!is_json("{} {}"));
    }

    #[test]
    fn indents_json_text_like_the_pretty_printer() {
        for text in [
            r#"{"a":1,"b":[true,null,{"c":"d"}],"e":{},"f":[],"g":"x"}"#,
            r#"[{"a":[[1,2],[3]]},"b",-1.5]"#,
            r#""only a string""#,
            "17",
            "{}",
            "[]",
        ] {
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(indent_valid_json(text), serde_json::to_string_pretty(&value).unwrap());
        }
    }

    #[test]
    fn keeps_the_text_of_each_value() {
        assert_eq!(
            indent_valid_json(r#"{"amount": 1500000.00, "id": 12345678901234567890123, "rate": 1E-7}"#),
            "{\n  \"amount\": 1500000.00,\n  \"id\": 12345678901234567890123,\n  \"rate\": 1E-7\n}"
        );
        assert_eq!(
            indent_valid_json(r#"{"text":"a \"quoted\" {word}, [x]: y\\","u":"\u00e9"}"#),
            "{\n  \"text\": \"a \\\"quoted\\\" {word}, [x]: y\\\\\",\n  \"u\": \"\\u00e9\"\n}"
        );
        assert_eq!(
            indent_valid_json("{ \"a\" :\n [ ] ,\t\"b\": { } }"),
            "{\n  \"a\": [],\n  \"b\": {}\n}"
        );
    }

    #[test]
    fn indents_a_deep_value() {
        let depth = 300;
        let text = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(is_json(&text));
        let indented = indent_valid_json(&text);
        assert_eq!(indented.lines().count(), 2 * depth - 1);
        assert!(indented.ends_with("\n]"));
    }

    #[test]
    fn writes_a_json_string() {
        assert_eq!(json_string("a \"b\"\n"), r#""a \"b\"\n""#);
    }
}
