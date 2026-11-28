use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinSet;

const SSL_REQUEST: i32 = 80877103;
const CANCEL_REQUEST: i32 = 80877102;
const TEXT_TYPE: i32 = 25;
const SLEEP_LIMIT: Duration = Duration::from_secs(30);

const CATALOG: [(&str, Option<&str>, Option<&str>); 4] = [
    ("public", Some("customers"), Some("r")),
    ("public", Some("order_totals"), Some("v")),
    ("public", Some("orders"), Some("r")),
    ("reporting", None, None),
];

enum Reply {
    Send(Vec<u8>),
    SendThenClose(Vec<u8>),
    Close,
}

pub async fn serve(listener: TcpListener) {
    let cancel = Arc::new(Notify::new());
    let mut connections = JoinSet::new();
    while let Ok((stream, _)) = listener.accept().await {
        connections.spawn(handle(stream, cancel.clone()));
    }
}

fn message(buffer: &mut Vec<u8>, tag: u8, body: &[u8]) {
    buffer.push(tag);
    buffer.extend_from_slice(&((body.len() + 4) as i32).to_be_bytes());
    buffer.extend_from_slice(body);
}

fn text(body: &mut Vec<u8>, value: &str) {
    body.extend_from_slice(value.as_bytes());
    body.push(0);
}

fn parameter(buffer: &mut Vec<u8>, name: &str, value: &str) {
    let mut body = Vec::new();
    text(&mut body, name);
    text(&mut body, value);
    message(buffer, b'S', &body);
}

fn row_description(buffer: &mut Vec<u8>, columns: &[&str]) {
    let mut body = Vec::new();
    body.extend_from_slice(&(columns.len() as i16).to_be_bytes());
    for column in columns {
        text(&mut body, column);
        body.extend_from_slice(&0i32.to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes());
        body.extend_from_slice(&TEXT_TYPE.to_be_bytes());
        body.extend_from_slice(&(-1i16).to_be_bytes());
        body.extend_from_slice(&(-1i32).to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes());
    }
    message(buffer, b'T', &body);
}

fn data_row(buffer: &mut Vec<u8>, values: &[Option<&str>]) {
    let mut body = Vec::new();
    body.extend_from_slice(&(values.len() as i16).to_be_bytes());
    for value in values {
        match value {
            Some(value) => {
                body.extend_from_slice(&(value.len() as i32).to_be_bytes());
                body.extend_from_slice(value.as_bytes());
            }
            None => body.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    message(buffer, b'D', &body);
}

fn complete(buffer: &mut Vec<u8>, tag: &str) {
    let mut body = Vec::new();
    text(&mut body, tag);
    message(buffer, b'C', &body);
}

fn error(buffer: &mut Vec<u8>, code: &str, description: &str) {
    let mut body = Vec::new();
    for (field, value) in [(b'S', "ERROR"), (b'V', "ERROR"), (b'C', code), (b'M', description)] {
        body.push(field);
        text(&mut body, value);
    }
    body.push(0);
    message(buffer, b'E', &body);
}

fn ready(buffer: &mut Vec<u8>) {
    message(buffer, b'Z', b"I");
}

fn series_length(statement: &str) -> Option<usize> {
    let (_, rest) = statement.split_once("generate_series(1,")?;
    rest.split(')').next()?.trim().parse().ok()
}

async fn respond(sql: &str, cancel: &Notify) -> Reply {
    let mut buffer = Vec::new();
    for statement in sql.split(';').map(str::trim).filter(|statement| !statement.is_empty()) {
        let lower = statement.to_lowercase();
        if lower.contains("drop_connection") {
            return Reply::Close;
        }
        if lower.contains("admin_shutdown") {
            error(&mut buffer, "57P01", "terminating connection due to administrator command");
            return Reply::SendThenClose(buffer);
        }
        if lower.contains("syntax_error") {
            error(&mut buffer, "42601", "syntax error at or near \"syntax_error\"");
            break;
        }
        if lower.contains("pg_sleep") {
            tokio::select! {
                _ = cancel.notified() => {
                    error(&mut buffer, "57014", "canceling statement due to user request");
                    break;
                }
                _ = tokio::time::sleep(SLEEP_LIMIT) => {
                    row_description(&mut buffer, &["pg_sleep"]);
                    data_row(&mut buffer, &[Some("")]);
                    complete(&mut buffer, "SELECT 1");
                }
            }
        } else if lower.contains("pg_namespace") {
            row_description(&mut buffer, &["nspname", "relname", "relkind"]);
            for (schema, name, kind) in CATALOG {
                data_row(&mut buffer, &[Some(schema), name, kind]);
            }
            complete(&mut buffer, &format!("SELECT {}", CATALOG.len()));
        } else if let Some(length) = series_length(&lower) {
            row_description(&mut buffer, &["n", "label"]);
            for n in 1..=length {
                data_row(&mut buffer, &[Some(&n.to_string()), Some(&format!("row {n}"))]);
            }
            complete(&mut buffer, &format!("SELECT {length}"));
        } else if lower == "select 1" {
            row_description(&mut buffer, &["?column?"]);
            data_row(&mut buffer, &[Some("1")]);
            complete(&mut buffer, "SELECT 1");
        } else if lower.starts_with("select") {
            row_description(&mut buffer, &["id", "order_no", "status", "total", "note"]);
            for n in 1..=25 {
                let status = ["OPEN", "PAID", "SHIPPED", "CANCELLED"][n % 4];
                let note = (n % 5 != 0).then(|| format!("note {n}"));
                data_row(
                    &mut buffer,
                    &[
                        Some(&n.to_string()),
                        Some(&format!("ORD-{n:05}")),
                        Some(status),
                        Some(&format!("{}.50", n * 12)),
                        note.as_deref(),
                    ],
                );
            }
            complete(&mut buffer, "SELECT 25");
        } else if lower.starts_with("update") {
            complete(&mut buffer, "UPDATE 3");
        } else {
            let tag = statement.split_whitespace().next().unwrap_or("OK").to_uppercase();
            complete(&mut buffer, &tag);
        }
    }
    ready(&mut buffer);
    Reply::Send(buffer)
}

async fn handle(mut stream: TcpStream, cancel: Arc<Notify>) -> std::io::Result<()> {
    loop {
        let length = stream.read_i32().await?;
        let code = stream.read_i32().await?;
        let mut body = vec![0u8; (length - 8).max(0) as usize];
        stream.read_exact(&mut body).await?;
        match code {
            SSL_REQUEST => stream.write_all(b"N").await?,
            CANCEL_REQUEST => {
                cancel.notify_waiters();
                return Ok(());
            }
            _ => break,
        }
    }

    let mut greeting = Vec::new();
    message(&mut greeting, b'R', &0i32.to_be_bytes());
    parameter(&mut greeting, "server_version", "16.0");
    parameter(&mut greeting, "client_encoding", "UTF8");
    parameter(&mut greeting, "standard_conforming_strings", "on");
    let mut key = Vec::new();
    key.extend_from_slice(&4242i32.to_be_bytes());
    key.extend_from_slice(&1717i32.to_be_bytes());
    message(&mut greeting, b'K', &key);
    ready(&mut greeting);
    stream.write_all(&greeting).await?;

    loop {
        let tag = stream.read_u8().await?;
        let length = stream.read_i32().await?;
        let mut body = vec![0u8; (length - 4).max(0) as usize];
        stream.read_exact(&mut body).await?;
        match tag {
            b'Q' => {
                let sql = String::from_utf8_lossy(&body);
                match respond(sql.trim_end_matches('\0'), &cancel).await {
                    Reply::Send(reply) => stream.write_all(&reply).await?,
                    Reply::SendThenClose(reply) => {
                        stream.write_all(&reply).await?;
                        return Ok(());
                    }
                    Reply::Close => return Ok(()),
                }
            }
            b'X' => return Ok(()),
            _ => {}
        }
    }
}
