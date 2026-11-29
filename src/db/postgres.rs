use std::error::Error as _;
use std::time::Duration;

use futures::{TryStreamExt as _, pin_mut};
use native_tls::TlsConnector;
use postgres_native_tls::MakeTlsConnector;
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, SimpleQueryMessage};

use super::edit::sql_literal;
use super::{DbError, DbObject, Namespace, ObjectKind, QueryOutput};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const CATALOG_QUERY: &str = "SELECT n.nspname, c.relname, c.relkind \
    FROM pg_catalog.pg_namespace n \
    LEFT JOIN pg_catalog.pg_class c \
      ON c.relnamespace = n.oid AND c.relkind IN ('r', 'p', 'f', 'v', 'm') \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') \
      AND n.nspname !~ '^pg_(toast|temp)' \
    ORDER BY n.nspname, c.relname";

pub struct PgSession {
    metadata: Client,
    user: Client,
    tls: MakeTlsConnector,
}

#[derive(Debug, PartialEq, Eq)]
struct TlsPlan {
    uri: String,
    mode: Option<SslMode>,
    verify_certificate: bool,
    verify_host: bool,
}

fn tls_plan(uri: &str) -> Result<TlsPlan, DbError> {
    let (uri, mode) = take_query_parameter(uri, "sslmode");
    let plan = |mode, verify_certificate, verify_host| TlsPlan {
        uri: uri.clone(),
        mode,
        verify_certificate,
        verify_host,
    };
    match mode.as_deref() {
        None => Ok(plan(None, false, false)),
        Some("disable") => Ok(plan(Some(SslMode::Disable), false, false)),
        Some("allow") | Some("prefer") => Ok(plan(Some(SslMode::Prefer), false, false)),
        Some("require") => Ok(plan(Some(SslMode::Require), false, false)),
        Some("verify-ca") => Ok(plan(Some(SslMode::Require), true, false)),
        Some("verify-full") => Ok(plan(Some(SslMode::Require), true, true)),
        Some(other) => Err(DbError::new(format!("The sslmode \"{other}\" is not valid."))),
    }
}

fn take_query_parameter(uri: &str, name: &str) -> (String, Option<String>) {
    let Some((base, query)) = uri.split_once('?') else {
        return (uri.to_string(), None);
    };
    let mut value = None;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let (key, found) = pair.split_once('=').unwrap_or((pair, ""));
            if key.eq_ignore_ascii_case(name) {
                value = Some(found.to_ascii_lowercase());
                false
            } else {
                !pair.is_empty()
            }
        })
        .collect();
    let uri = if kept.is_empty() {
        base.to_string()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    (uri, value)
}

impl PgSession {
    pub async fn connect(uri: &str) -> Result<Self, DbError> {
        let plan = tls_plan(uri)?;
        let mut config: Config = plan
            .uri
            .parse()
            .map_err(|error: tokio_postgres::Error| DbError::new(describe(&error)))?;
        if let Some(mode) = plan.mode {
            config.ssl_mode(mode);
        }
        if config.get_connect_timeout().is_none() {
            config.connect_timeout(CONNECT_TIMEOUT);
        }
        if config.get_application_name().is_none() {
            config.application_name("Heimlich");
        }
        config
            .keepalives(true)
            .keepalives_idle(Duration::from_secs(10))
            .keepalives_interval(Duration::from_secs(5))
            .keepalives_retries(3);

        let connector = TlsConnector::builder()
            .danger_accept_invalid_certs(!plan.verify_certificate)
            .danger_accept_invalid_hostnames(!plan.verify_host)
            .build()
            .map_err(|error| DbError::new(format!("TLS setup failed: {error}")))?;
        let tls = MakeTlsConnector::new(connector);

        let metadata = open(&config, &tls).await?;
        let user = open(&config, &tls).await?;
        Ok(Self {
            metadata,
            user,
            tls,
        })
    }

    pub async fn ping(&self) -> Result<(), DbError> {
        if self.user.is_closed() {
            return Err(DbError::lost("The server closed the query connection."));
        }
        self.metadata
            .simple_query("SELECT 1")
            .await
            .map(|_| ())
            .map_err(to_error)
    }

    pub async fn namespaces(&self) -> Result<Vec<Namespace>, DbError> {
        let messages = self
            .metadata
            .simple_query(CATALOG_QUERY)
            .await
            .map_err(to_error)?;
        let mut namespaces: Vec<Namespace> = Vec::new();
        for message in messages {
            let SimpleQueryMessage::Row(row) = message else {
                continue;
            };
            let schema = row.get(0).unwrap_or_default();
            if namespaces.last().is_none_or(|last| last.name != schema) {
                namespaces.push(Namespace {
                    name: schema.to_string(),
                    objects: Some(Vec::new()),
                });
            }
            let (Some(name), Some(kind)) = (row.get(1), row.get(2)) else {
                continue;
            };
            let kind = match kind {
                "v" | "m" => ObjectKind::View,
                _ => ObjectKind::Table,
            };
            if let Some(objects) = namespaces.last_mut().and_then(|last| last.objects.as_mut()) {
                objects.push(DbObject {
                    name: name.to_string(),
                    kind,
                });
            }
        }
        Ok(namespaces)
    }

    pub async fn objects(&self, schema: &str) -> Result<Vec<DbObject>, DbError> {
        Ok(self
            .namespaces()
            .await?
            .into_iter()
            .find(|namespace| namespace.name == schema)
            .and_then(|namespace| namespace.objects)
            .unwrap_or_default())
    }

    pub async fn run_sql(&self, sql: &str, max_rows: usize) -> Result<QueryOutput, DbError> {
        let stream = self.user.simple_query_raw(sql).await.map_err(to_error)?;
        pin_mut!(stream);
        let mut output = QueryOutput::default();
        let mut total_rows = 0usize;
        let mut statements = 0usize;
        let mut has_result_set = false;
        let mut last_count = 0u64;
        while let Some(message) = stream.try_next().await.map_err(to_error)? {
            match message {
                SimpleQueryMessage::RowDescription(columns) => {
                    output.columns = columns.iter().map(|column| column.name().to_string()).collect();
                    output.rows.clear();
                    total_rows = 0;
                    has_result_set = true;
                }
                SimpleQueryMessage::Row(row) => {
                    total_rows += 1;
                    if output.rows.len() < max_rows {
                        output.rows.push(
                            (0..row.len())
                                .map(|index| row.get(index).map(str::to_string))
                                .collect(),
                        );
                    }
                }
                SimpleQueryMessage::CommandComplete(count) => {
                    statements += 1;
                    last_count = count;
                }
                _ => {}
            }
        }
        output.summary = summarize(has_result_set, total_rows, output.rows.len(), statements, last_count);
        Ok(output)
    }

    pub async fn primary_key(&self, table: &str) -> Result<Vec<String>, DbError> {
        let sql = format!(
            "SELECT a.attname \
             FROM pg_catalog.pg_index i \
             JOIN pg_catalog.pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey) \
             WHERE i.indrelid = {}::regclass AND i.indisprimary \
             ORDER BY array_position(i.indkey::int2[], a.attnum)",
            sql_literal(table)
        );
        let messages = self.user.simple_query(&sql).await.map_err(to_error)?;
        Ok(messages
            .into_iter()
            .filter_map(|message| match message {
                SimpleQueryMessage::Row(row) => row.get(0).map(str::to_string),
                _ => None,
            })
            .collect())
    }

    pub async fn update_row(&self, sql: &str) -> Result<Option<Vec<Option<String>>>, DbError> {
        let messages = self.user.simple_query(sql).await.map_err(to_error)?;
        Ok(messages.into_iter().find_map(|message| match message {
            SimpleQueryMessage::Row(row) => Some(
                (0..row.len())
                    .map(|index| row.get(index).map(str::to_string))
                    .collect(),
            ),
            _ => None,
        }))
    }

    pub async fn cancel(&self) {
        let token = self.user.cancel_token();
        let _ = tokio::time::timeout(Duration::from_secs(3), token.cancel_query(self.tls.clone())).await;
    }
}

fn summarize(
    has_result_set: bool,
    total_rows: usize,
    shown_rows: usize,
    statements: usize,
    last_count: u64,
) -> String {
    let rows = |count: usize| if count == 1 { "row" } else { "rows" };
    let mut summary = if !has_result_set {
        format!("OK, {last_count} {} affected", rows(last_count as usize))
    } else if total_rows > shown_rows {
        format!("First {shown_rows} of {total_rows} rows")
    } else {
        format!("{total_rows} {}", rows(total_rows))
    };
    if statements > 1 {
        summary.push_str(&format!(" (last of {statements} statements)"));
    }
    summary
}

async fn open(config: &Config, tls: &MakeTlsConnector) -> Result<Client, DbError> {
    let (client, connection) = config.connect(tls.clone()).await.map_err(to_error)?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(client)
}

pub fn quote_identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

pub fn browse_sql(schema: &str, table: &str, limit: usize) -> String {
    format!(
        "SELECT * FROM {}.{} LIMIT {limit};",
        quote_identifier(schema),
        quote_identifier(table)
    )
}

fn describe(error: &tokio_postgres::Error) -> String {
    if let Some(database) = error.as_db_error() {
        let mut message = format!("{}: {}", database.severity(), database.message());
        if let Some(detail) = database.detail() {
            message.push_str(&format!("\nDetail: {detail}"));
        }
        if let Some(hint) = database.hint() {
            message.push_str(&format!("\nHint: {hint}"));
        }
        return message;
    }
    let mut message = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !message.contains(&text) {
            message.push_str(&format!(": {text}"));
        }
        source = cause.source();
    }
    message
}

fn to_error(error: tokio_postgres::Error) -> DbError {
    let message = describe(&error);
    let connection_lost = match error.as_db_error() {
        Some(database) => {
            let code = database.code().code();
            code.starts_with("08") || matches!(code, "57P01" | "57P02" | "57P03")
        }
        None => {
            error.is_closed()
                || error
                    .source()
                    .is_some_and(|cause| cause.downcast_ref::<std::io::Error>().is_some())
                || message.contains("error connecting")
                || message.contains("timed out")
        }
    };
    DbError {
        message,
        connection_lost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_sslmode_out_of_the_uri() {
        let (uri, value) = take_query_parameter("postgres://h/db?a=1&sslmode=Verify-Full&b=2", "sslmode");
        assert_eq!(uri, "postgres://h/db?a=1&b=2");
        assert_eq!(value.as_deref(), Some("verify-full"));

        let (uri, value) = take_query_parameter("postgres://h/db?sslmode=require", "sslmode");
        assert_eq!(uri, "postgres://h/db");
        assert_eq!(value.as_deref(), Some("require"));

        let (uri, value) = take_query_parameter("postgres://h/db", "sslmode");
        assert_eq!(uri, "postgres://h/db");
        assert_eq!(value, None);
    }

    #[test]
    fn maps_the_sslmode_to_a_tls_plan() {
        let plan = tls_plan("postgres://h/db?sslmode=verify-ca").unwrap();
        assert_eq!(plan.mode, Some(SslMode::Require));
        assert!(plan.verify_certificate);
        assert!(!plan.verify_host);

        let plan = tls_plan("postgres://h/db?sslmode=verify-full").unwrap();
        assert!(plan.verify_certificate && plan.verify_host);

        let plan = tls_plan("postgres://h/db?sslmode=require").unwrap();
        assert_eq!(plan.mode, Some(SslMode::Require));
        assert!(!plan.verify_certificate);

        assert_eq!(tls_plan("postgres://h/db").unwrap().mode, None);
        assert!(tls_plan("postgres://h/db?sslmode=bogus").is_err());
    }

    #[test]
    fn quotes_identifiers() {
        assert_eq!(quote_identifier("orders"), "\"orders\"");
        assert_eq!(quote_identifier("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(
            browse_sql("public", "Order Items", 200),
            "SELECT * FROM \"public\".\"Order Items\" LIMIT 200;"
        );
    }

    #[test]
    fn summarizes_results() {
        assert_eq!(summarize(true, 1, 1, 1, 1), "1 row");
        assert_eq!(summarize(true, 12, 12, 1, 12), "12 rows");
        assert_eq!(summarize(true, 9000, 5000, 1, 9000), "First 5000 of 9000 rows");
        assert_eq!(summarize(false, 0, 0, 1, 3), "OK, 3 rows affected");
        assert_eq!(summarize(true, 2, 2, 3, 2), "2 rows (last of 3 statements)");
    }
}
