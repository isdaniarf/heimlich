use std::error::Error as _;
use std::time::Duration;

use futures::{TryStreamExt as _, pin_mut};
use native_tls::TlsConnector;
use postgres_native_tls::MakeTlsConnector;
use tokio_postgres::config::SslMode;
use tokio_postgres::types::{Kind, Type};
use tokio_postgres::{Client, Config, SimpleQueryMessage, SimpleQueryRow};

use super::edit::sql_literal;
use super::json_text::looks_like_json;
use super::sql_scan::last_statement;
use super::{DbError, DbObject, Namespace, ObjectKind, QueryOutput};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const TYPE_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const METADATA_SETUP: &str = "SET lock_timeout = 1000";
const CATALOG_QUERY: &str = "SELECT n.nspname, c.relname, c.relkind \
    FROM pg_catalog.pg_namespace n \
    LEFT JOIN pg_catalog.pg_class c \
      ON c.relnamespace = n.oid AND c.relkind IN ('r', 'p', 'f', 'v', 'm') \
    WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') \
      AND n.nspname !~ '^pg_(toast|temp)' \
    ORDER BY n.nspname, c.relname";

const RELATION_KINDS: &str = "('r', 'p', 'f', 'v', 'm')";

pub struct PgSession {
    metadata: Client,
    user: Client,
    tls: MakeTlsConnector,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RelationKind {
    #[default]
    Table,
    Partitioned,
    Foreign,
    View,
    Materialized,
}

impl RelationKind {
    fn from_code(code: &str) -> Option<Self> {
        match code {
            "r" => Some(Self::Table),
            "p" => Some(Self::Partitioned),
            "f" => Some(Self::Foreign),
            "v" => Some(Self::View),
            "m" => Some(Self::Materialized),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::Partitioned => "partitioned table",
            Self::Foreign => "foreign table",
            Self::View => "view",
            Self::Materialized => "materialized view",
        }
    }

    pub fn has_storage(self) -> bool {
        matches!(self, Self::Table | Self::Materialized)
    }

    pub fn has_indexes(self) -> bool {
        matches!(self, Self::Table | Self::Partitioned | Self::Materialized)
    }

    pub fn has_constraints(self) -> bool {
        matches!(self, Self::Table | Self::Partitioned | Self::Foreign)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableColumn {
    pub name: String,
    pub data_type: String,
    pub not_null: bool,
    pub default: Option<String>,
    pub identity: bool,
    pub generated: bool,
    pub primary_key: bool,
    pub comment: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableIndex {
    pub name: String,
    pub method: String,
    pub primary: bool,
    pub unique: bool,
    pub valid: bool,
    pub partial: bool,
    pub definition: String,
    pub size: Option<i64>,
    pub scans: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableConstraint {
    pub name: String,
    pub definition: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableReference {
    pub name: String,
    pub table: String,
    pub definition: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TableDetails {
    pub schema: String,
    pub name: String,
    pub kind: RelationKind,
    pub comment: Option<String>,
    pub rows: Option<i64>,
    pub table_size: Option<i64>,
    pub index_size: Option<i64>,
    pub total_size: Option<i64>,
    pub definition: Option<String>,
    pub columns: Vec<TableColumn>,
    pub indexes: Vec<TableIndex>,
    pub constraints: Vec<TableConstraint>,
    pub references: Vec<TableReference>,
}

pub fn column_properties(column: &TableColumn) -> Vec<&'static str> {
    let flags = [
        (column.primary_key, "primary key"),
        (column.not_null, "not null"),
        (column.identity, "identity"),
        (column.generated, "generated"),
    ];
    flags
        .into_iter()
        .filter_map(|(enabled, label)| enabled.then_some(label))
        .collect()
}

pub fn table_index_properties(index: &TableIndex) -> Vec<String> {
    let mut properties = Vec::new();
    if index.primary {
        properties.push("primary key".to_string());
    } else if index.unique {
        properties.push("unique".to_string());
    }
    if index.method != "btree" && !index.method.is_empty() {
        properties.push(index.method.clone());
    }
    if index.partial {
        properties.push("partial".to_string());
    }
    if !index.valid {
        properties.push("invalid".to_string());
    }
    properties
}

pub fn index_keys(definition: &str) -> &str {
    definition
        .split_once(" USING ")
        .and_then(|(_, rest)| rest.split_once(' '))
        .map_or(definition, |(_, keys)| keys)
}

fn relation_sql(schema: Option<&str>, name: &str) -> String {
    let filter = match schema {
        Some(schema) => format!("n.nspname = {} AND c.relname = {}", sql_literal(schema), sql_literal(name)),
        None => format!("c.oid = pg_catalog.to_regclass({})", sql_literal(&quote_identifier(name))),
    };
    format!(
        "SELECT c.oid, n.nspname, c.relname, c.relkind, c.reltuples::bigint, \
           pg_catalog.pg_table_size(c.oid), pg_catalog.pg_indexes_size(c.oid), \
           pg_catalog.pg_total_relation_size(c.oid), \
           pg_catalog.obj_description(c.oid, 'pg_class'), \
           CASE WHEN c.relkind IN ('v', 'm') THEN pg_catalog.pg_get_viewdef(c.oid, true) END, \
           pg_catalog.current_setting('server_version_num') \
         FROM pg_catalog.pg_class c \
         JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace \
         WHERE {filter} AND c.relkind IN {RELATION_KINDS}"
    )
}

fn details_sql(oid: u32, version: i64) -> String {
    let identity = if version >= 100_000 { "a.attidentity <> ''" } else { "false" };
    let generated = if version >= 120_000 { "a.attgenerated <> ''" } else { "false" };
    let own_reference = if version >= 110_000 { " AND con.conparentid = 0" } else { "" };
    format!(
        "SELECT a.attname, pg_catalog.format_type(a.atttypid, a.atttypmod), a.attnotnull, \
           pg_catalog.pg_get_expr(d.adbin, d.adrelid), {identity}, {generated}, \
           EXISTS (SELECT 1 FROM pg_catalog.pg_index i \
                   WHERE i.indrelid = a.attrelid AND i.indisprimary AND a.attnum = ANY (i.indkey)), \
           pg_catalog.col_description(a.attrelid, a.attnum) \
         FROM pg_catalog.pg_attribute a \
         LEFT JOIN pg_catalog.pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum \
         WHERE a.attrelid = {oid} AND a.attnum > 0 AND NOT a.attisdropped \
         ORDER BY a.attnum; \
         SELECT ic.relname, am.amname, i.indisprimary, i.indisunique, i.indisvalid, \
           i.indpred IS NOT NULL, pg_catalog.pg_get_indexdef(i.indexrelid), \
           pg_catalog.pg_relation_size(i.indexrelid), pg_catalog.pg_stat_get_numscans(i.indexrelid) \
         FROM pg_catalog.pg_index i \
         JOIN pg_catalog.pg_class ic ON ic.oid = i.indexrelid \
         JOIN pg_catalog.pg_am am ON am.oid = ic.relam \
         WHERE i.indrelid = {oid} \
         ORDER BY i.indisprimary DESC, ic.relname; \
         SELECT con.conname, pg_catalog.pg_get_constraintdef(con.oid, true) \
         FROM pg_catalog.pg_constraint con \
         WHERE con.conrelid = {oid} AND con.contype <> 'n' \
         ORDER BY pg_catalog.strpos('pufcxt', con.contype::text), con.conname; \
         SELECT con.conname, con.conrelid::pg_catalog.regclass::text, \
           pg_catalog.pg_get_constraintdef(con.oid, true) \
         FROM pg_catalog.pg_constraint con \
         WHERE con.confrelid = {oid} AND con.contype = 'f'{own_reference} \
         ORDER BY 2, 1"
    )
}

fn result_sets(messages: Vec<SimpleQueryMessage>) -> Vec<Vec<SimpleQueryRow>> {
    let mut sets = Vec::new();
    let mut current = Vec::new();
    for message in messages {
        match message {
            SimpleQueryMessage::Row(row) => current.push(row),
            SimpleQueryMessage::CommandComplete(_) => sets.push(std::mem::take(&mut current)),
            _ => {}
        }
    }
    sets
}

fn cell(row: &SimpleQueryRow, index: usize) -> Option<String> {
    row.try_get(index).ok().flatten().map(str::to_string)
}

fn required(row: &SimpleQueryRow, index: usize) -> String {
    cell(row, index).unwrap_or_default()
}

fn flag(row: &SimpleQueryRow, index: usize) -> bool {
    row.try_get(index).ok().flatten() == Some("t")
}

fn number(row: &SimpleQueryRow, index: usize) -> Option<i64> {
    row.try_get(index).ok().flatten()?.parse().ok()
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
        let _ = metadata.batch_execute(METADATA_SETUP).await;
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
        output.json_columns = self.json_columns(sql, &output).await;
        Ok(output)
    }

    async fn json_columns(&self, sql: &str, output: &QueryOutput) -> Vec<bool> {
        if !has_json_text(&output.rows) {
            return Vec::new();
        }
        let Some(statement) = last_statement(sql) else {
            return Vec::new();
        };
        let lookup = tokio::time::timeout(TYPE_LOOKUP_TIMEOUT, self.metadata.prepare(statement));
        let Ok(Ok(prepared)) = lookup.await else {
            return Vec::new();
        };
        let columns = prepared.columns();
        let same_names = columns.len() == output.columns.len()
            && columns.iter().zip(&output.columns).all(|(column, name)| column.name() == name);
        if !same_names {
            return Vec::new();
        }
        columns.iter().map(|column| is_json_type(column.type_())).collect()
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

    pub async fn table_details(&self, schema: Option<&str>, name: &str) -> Result<TableDetails, DbError> {
        let messages = self
            .metadata
            .simple_query(&relation_sql(schema, name))
            .await
            .map_err(to_error)?;
        let relation = result_sets(messages).into_iter().flatten().next();
        let found = relation.and_then(|row| {
            let oid = cell(&row, 0)?.parse::<u32>().ok()?;
            let kind = RelationKind::from_code(&cell(&row, 3)?)?;
            Some((row, oid, kind))
        });
        let Some((row, oid, kind)) = found else {
            let label = match schema {
                Some(schema) => format!("{schema}.{name}"),
                None => name.to_string(),
            };
            return Err(DbError::new(format!("PostgreSQL found no table and no view with the name {label}.")));
        };
        let size = |index: usize| number(&row, index).filter(|_| kind.has_storage());
        let mut details = TableDetails {
            schema: required(&row, 1),
            name: required(&row, 2),
            kind,
            comment: cell(&row, 8),
            rows: number(&row, 4).filter(|rows| *rows >= 0 && kind != RelationKind::View),
            table_size: size(5),
            index_size: size(6),
            total_size: size(7),
            definition: cell(&row, 9),
            ..TableDetails::default()
        };
        let version = number(&row, 10).unwrap_or(0);
        let messages = self
            .metadata
            .simple_query(&details_sql(oid, version))
            .await
            .map_err(to_error)?;
        let mut sets = result_sets(messages).into_iter();
        let mut next = || sets.next().unwrap_or_default();
        details.columns = next()
            .iter()
            .map(|row| TableColumn {
                name: required(row, 0),
                data_type: required(row, 1),
                not_null: flag(row, 2),
                default: cell(row, 3),
                identity: flag(row, 4),
                generated: flag(row, 5),
                primary_key: flag(row, 6),
                comment: cell(row, 7),
            })
            .collect();
        details.indexes = next()
            .iter()
            .map(|row| TableIndex {
                name: required(row, 0),
                method: required(row, 1),
                primary: flag(row, 2),
                unique: flag(row, 3),
                valid: flag(row, 4),
                partial: flag(row, 5),
                definition: required(row, 6),
                size: number(row, 7),
                scans: number(row, 8),
            })
            .collect();
        details.constraints = next()
            .iter()
            .map(|row| TableConstraint {
                name: required(row, 0),
                definition: required(row, 1),
            })
            .collect();
        details.references = next()
            .iter()
            .map(|row| TableReference {
                name: required(row, 0),
                table: required(row, 1),
                definition: required(row, 2),
            })
            .collect();
        Ok(details)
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

fn has_json_text(rows: &[Vec<Option<String>>]) -> bool {
    rows.iter().flatten().flatten().any(|cell| looks_like_json(cell))
}

fn is_json_type(data_type: &Type) -> bool {
    match data_type.kind() {
        Kind::Domain(base) => is_json_type(base),
        _ => *data_type == Type::JSON || *data_type == Type::JSONB,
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
    fn lists_the_properties_of_a_column_and_of_an_index() {
        let column = TableColumn {
            name: "id".to_string(),
            not_null: true,
            identity: true,
            primary_key: true,
            ..TableColumn::default()
        };
        assert_eq!(column_properties(&column), ["primary key", "not null", "identity"]);
        assert!(column_properties(&TableColumn::default()).is_empty());
        let generated = TableColumn {
            generated: true,
            ..TableColumn::default()
        };
        assert_eq!(column_properties(&generated), ["generated"]);

        let index = |method: &str, primary, unique, valid, partial| TableIndex {
            method: method.to_string(),
            primary,
            unique,
            valid,
            partial,
            ..TableIndex::default()
        };
        assert_eq!(table_index_properties(&index("btree", true, true, true, false)), ["primary key"]);
        assert_eq!(table_index_properties(&index("btree", false, true, true, true)), ["unique", "partial"]);
        assert_eq!(table_index_properties(&index("gin", false, false, false, false)), ["gin", "invalid"]);
        assert!(table_index_properties(&index("btree", false, false, true, false)).is_empty());
    }

    #[test]
    fn shows_the_keys_of_an_index_definition() {
        assert_eq!(
            index_keys("CREATE UNIQUE INDEX orders_pkey ON public.orders USING btree (id)"),
            "(id)"
        );
        assert_eq!(
            index_keys("CREATE INDEX open_orders ON shop.orders USING btree (customer_id, created_at DESC) INCLUDE (total) WHERE (status = 'OPEN'::text)"),
            "(customer_id, created_at DESC) INCLUDE (total) WHERE (status = 'OPEN'::text)"
        );
        assert_eq!(index_keys("something else"), "something else");
    }

    #[test]
    fn builds_the_table_information_statements() {
        let by_name = relation_sql(Some("shop"), "it's");
        assert!(by_name.contains("n.nspname = 'shop' AND c.relname = 'it''s'"), "{by_name}");
        let by_path = relation_sql(None, "Order Items");
        assert!(by_path.contains("c.oid = pg_catalog.to_regclass('\"Order Items\"')"), "{by_path}");

        let current = details_sql(16_401, 180_000);
        assert_eq!(current.matches("= 16401").count(), 4);
        assert!(current.contains("a.attidentity <> ''") && current.contains("a.attgenerated <> ''"));
        assert!(current.contains("con.conparentid = 0"));
        assert_eq!(current.matches(';').count(), 3);
        let old = details_sql(1, 90_600);
        assert!(!old.contains("attidentity") && !old.contains("attgenerated") && !old.contains("conparentid"));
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
