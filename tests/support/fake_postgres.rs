use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio::task::JoinSet;

const SSL_REQUEST: i32 = 80877103;
const CANCEL_REQUEST: i32 = 80877102;
const TEXT_TYPE: i32 = 25;
const INT4_TYPE: i32 = 23;
const JSON_TYPE: i32 = 114;
const JSONB_TYPE: i32 = 3802;
const TEXT_ARRAY_TYPE: i32 = 1009;
const SLEEP_LIMIT: Duration = Duration::from_secs(30);

const CATALOG: [(&str, Option<&str>, Option<&str>); 4] = [
    ("public", Some("customers"), Some("r")),
    ("public", Some("order_totals"), Some("v")),
    ("public", Some("orders"), Some("r")),
    ("reporting", None, None),
];

const ORDERS_OID: &str = "16401";
const CUSTOMERS_OID: &str = "16402";
const ORDER_TOTALS_OID: &str = "16403";
const ORDER_TOTALS_DEFINITION: &str = " SELECT status,\n    sum(total) AS total\n   FROM orders\n  GROUP BY status;";

type Row = &'static [Option<&'static str>];

const PAYMENT_COLUMNS: [(&str, i32); 5] = [
    ("id", INT4_TYPE),
    ("payer", TEXT_TYPE),
    ("primary_bill_key", JSONB_TYPE),
    ("tags", TEXT_ARRAY_TYPE),
    ("history", JSON_TYPE),
];

const PAYMENTS: [Row; 3] = [
    &[
        Some("1"),
        Some("Ana"),
        Some(r#"{"key": "PHONE_NUMBER", "value": "085512349999"}"#),
        Some("{}"),
        Some(r#"[{"at": "2026-12-01", "amount": 1500000.00}, {"at": "2026-12-02", "amount": 250.50}]"#),
    ],
    &[
        Some("2"),
        Some(r#"{"name": "Budi"}"#),
        Some(r#"{"key": "EMAIL", "value": "budi@example.com", "verified": true, "aliases": []}"#),
        Some("{vip,new}"),
        None,
    ],
    &[Some("3"), Some("Citra"), None, None, Some("[]")],
];

fn rows(buffer: &mut Vec<u8>, columns: &[&str], rows: &[Row]) {
    row_description(buffer, columns);
    for row in rows {
        data_row(buffer, row);
    }
    complete(buffer, &format!("SELECT {}", rows.len()));
}

fn relation(buffer: &mut Vec<u8>, statement: &str) {
    let named = |name: &str| statement.contains(&format!("'{name}'")) || statement.contains(&format!("\"{name}\"")); 
    let found: &[Row] = if named("orders") {
        &[&[
            Some(ORDERS_OID),
            Some("public"),
            Some("orders"),
            Some("r"),
            Some("25"),
            Some("16384"),
            Some("49152"),
            Some("65536"),
            Some("The orders of the shop"),
            None,
            Some("160000"),
        ]]
    } else if named("customers") {
        &[&[
            Some(CUSTOMERS_OID),
            Some("public"),
            Some("customers"),
            Some("r"),
            Some("-1"),
            Some("8192"),
            Some("16384"),
            Some("24576"),
            None,
            None,
            Some("160000"),
        ]]
    } else if named("order_totals") {
        &[&[
            Some(ORDER_TOTALS_OID),
            Some("public"),
            Some("order_totals"),
            Some("v"),
            Some("-1"),
            Some("0"),
            Some("0"),
            Some("0"),
            None,
            Some(ORDER_TOTALS_DEFINITION),
            Some("160000"),
        ]]
    } else {
        &[]
    };
    rows(buffer, &["oid", "nspname", "relname", "relkind", "reltuples", "table", "indexes", "total", "comment", "definition", "version"], found);
}

fn table_columns(buffer: &mut Vec<u8>, statement: &str) {
    let found: &[Row] = if statement.contains(ORDERS_OID) {
        &[
            &[Some("id"), Some("integer"), Some("t"), None, Some("t"), Some("f"), Some("t"), None],
            &[Some("order_no"), Some("text"), Some("t"), None, Some("f"), Some("f"), Some("f"), None],
            &[Some("status"), Some("text"), Some("t"), Some("'OPEN'::text"), Some("f"), Some("f"), Some("f"), None],
            &[Some("total"), Some("numeric(12,2)"), Some("f"), None, Some("f"), Some("f"), Some("f"), None],
            &[Some("total_cents"), Some("bigint"), Some("f"), Some("((total * (100)::numeric))::bigint"), Some("f"), Some("t"), Some("f"), None],
            &[Some("note"), Some("text"), Some("f"), None, Some("f"), Some("f"), Some("f"), Some("A free text note")],
        ]
    } else if statement.contains(ORDER_TOTALS_OID) {
        &[
            &[Some("status"), Some("text"), Some("f"), None, Some("f"), Some("f"), Some("f"), None],
            &[Some("total"), Some("numeric"), Some("f"), None, Some("f"), Some("f"), Some("f"), None],
        ]
    } else {
        &[
            &[Some("id"), Some("integer"), Some("t"), None, Some("f"), Some("f"), Some("t"), None],
            &[Some("name"), Some("text"), Some("t"), None, Some("f"), Some("f"), Some("f"), None],
        ]
    };
    rows(buffer, &["attname", "type", "notnull", "default", "identity", "generated", "primary", "comment"], found);
}

fn table_indexes(buffer: &mut Vec<u8>, statement: &str) {
    let found: &[Row] = if statement.contains(ORDERS_OID) {
        &[
            &[Some("orders_pkey"), Some("btree"), Some("t"), Some("t"), Some("t"), Some("f"), Some("CREATE UNIQUE INDEX orders_pkey ON public.orders USING btree (id)"), Some("16384"), Some("1240")],
            &[Some("orders_open"), Some("hash"), Some("f"), Some("f"), Some("t"), Some("t"), Some("CREATE INDEX orders_open ON public.orders USING hash (status) WHERE (status = 'OPEN'::text)"), Some("32768"), Some("0")],
            &[Some("orders_order_no_key"), Some("btree"), Some("f"), Some("t"), Some("t"), Some("f"), Some("CREATE UNIQUE INDEX orders_order_no_key ON public.orders USING btree (order_no)"), Some("16384"), Some("37")],
        ]
    } else if statement.contains(CUSTOMERS_OID) {
        &[&[Some("customers_pkey"), Some("btree"), Some("t"), Some("t"), Some("t"), Some("f"), Some("CREATE UNIQUE INDEX customers_pkey ON public.customers USING btree (id)"), Some("16384"), Some("12")]]
    } else {
        &[]
    };
    rows(buffer, &["relname", "amname", "primary", "unique", "valid", "partial", "definition", "size", "scans"], found);
}

fn table_constraints(buffer: &mut Vec<u8>, statement: &str) {
    let found: &[Row] = if statement.contains(ORDERS_OID) {
        &[
            &[Some("orders_pkey"), Some("PRIMARY KEY (id)")],
            &[Some("orders_order_no_key"), Some("UNIQUE (order_no)")],
            &[Some("orders_customer_id_fkey"), Some("FOREIGN KEY (customer_id) REFERENCES customers(id) ON DELETE CASCADE")],
            &[Some("orders_total_check"), Some("CHECK (total >= 0::numeric)")],
        ]
    } else if statement.contains(CUSTOMERS_OID) {
        &[&[Some("customers_pkey"), Some("PRIMARY KEY (id)")]]
    } else {
        &[]
    };
    rows(buffer, &["conname", "definition"], found);
}

fn table_references(buffer: &mut Vec<u8>, statement: &str) {
    let found: &[Row] = if statement.contains(CUSTOMERS_OID) {
        &[&[Some("orders_customer_id_fkey"), Some("orders"), Some("FOREIGN KEY (customer_id) REFERENCES customers(id) ON DELETE CASCADE")]]
    } else {
        &[]
    };
    rows(buffer, &["conname", "table", "definition"], found);
}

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
    let columns: Vec<(&str, i32)> = columns.iter().map(|column| (*column, TEXT_TYPE)).collect();
    typed_row_description(buffer, &columns);
}

fn typed_row_description(buffer: &mut Vec<u8>, columns: &[(&str, i32)]) {
    let mut body = Vec::new();
    body.extend_from_slice(&(columns.len() as i16).to_be_bytes());
    for (column, data_type) in columns {
        text(&mut body, column);
        body.extend_from_slice(&0i32.to_be_bytes());
        body.extend_from_slice(&0i16.to_be_bytes());
        body.extend_from_slice(&data_type.to_be_bytes());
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

fn prepared_columns(statement: &str) -> Option<&'static [(&'static str, i32)]> {
    let lower = statement.to_lowercase();
    if !lower.contains("payments") || lower.contains("unprepared") {
        None
    } else if lower.contains("other_columns") {
        Some(&PAYMENT_COLUMNS[..2])
    } else {
        Some(&PAYMENT_COLUMNS)
    }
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
        } else if lower.contains("payments") {
            typed_row_description(&mut buffer, &PAYMENT_COLUMNS);
            for row in PAYMENTS {
                data_row(&mut buffer, row);
            }
            complete(&mut buffer, &format!("SELECT {}", PAYMENTS.len()));
        } else if lower.contains("pg_total_relation_size") {
            relation(&mut buffer, &lower);
        } else if lower.contains("pg_attrdef") {
            table_columns(&mut buffer, &lower);
        } else if lower.contains("pg_get_indexdef") {
            table_indexes(&mut buffer, &lower);
        } else if lower.contains("confrelid") {
            table_references(&mut buffer, &lower);
        } else if lower.contains("pg_get_constraintdef") {
            table_constraints(&mut buffer, &lower);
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

    let mut prepared = None;
    let mut failed = false;
    loop {
        let tag = stream.read_u8().await?;
        let length = stream.read_i32().await?;
        let mut body = vec![0u8; (length - 4).max(0) as usize];
        stream.read_exact(&mut body).await?;
        let mut reply = Vec::new();
        match tag {
            b'P' => {
                let statement = body.split(|byte| *byte == 0).nth(1).unwrap_or_default();
                prepared = prepared_columns(&String::from_utf8_lossy(statement));
                failed = prepared.is_none();
                if failed {
                    error(&mut reply, "0A000", "the stub cannot prepare this statement");
                } else {
                    message(&mut reply, b'1', &[]);
                }
            }
            b'D' if !failed => {
                message(&mut reply, b't', &0i16.to_be_bytes());
                typed_row_description(&mut reply, prepared.unwrap_or_default());
            }
            b'C' if !failed => message(&mut reply, b'3', &[]),
            b'S' => {
                failed = false;
                ready(&mut reply);
            }
            _ => {}
        }
        stream.write_all(&reply).await?;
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
