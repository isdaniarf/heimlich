use std::time::Duration;

use futures::TryStreamExt as _;
use mongodb::Client;
use mongodb::bson::{Bson, Document, doc};
use mongodb::error::{Error, ErrorKind};
use mongodb::options::ClientOptions;

use super::{DbError, DbObject, Namespace, ObjectKind, QueryOutput};

const SELECTION_TIMEOUT: Duration = Duration::from_secs(8);
pub const MAX_FIND_LIMIT: i64 = 1_000;

#[derive(Clone, Debug, PartialEq)]
pub struct FindRequest {
    pub database: String,
    pub collection: String,
    pub filter: Document,
    pub sort: Option<Document>,
    pub skip: u64,
    pub limit: i64,
}

pub struct MongoSession {
    client: Client,
    default_database: Option<String>,
}

impl MongoSession {
    pub async fn connect(uri: &str) -> Result<Self, DbError> {
        let mut options = ClientOptions::parse(uri).await.map_err(to_error)?;
        options.app_name.get_or_insert_with(|| "Heimlich".to_string());
        options.server_selection_timeout.get_or_insert(SELECTION_TIMEOUT);
        options.connect_timeout.get_or_insert(SELECTION_TIMEOUT);
        let default_database = options.default_database.clone();
        let client = Client::with_options(options).map_err(to_error)?;
        let session = Self {
            client,
            default_database,
        };
        session.ping().await?;
        Ok(session)
    }

    pub async fn ping(&self) -> Result<(), DbError> {
        self.client
            .database("admin")
            .run_command(doc! {"ping": 1})
            .await
            .map(|_| ())
            .map_err(to_error)
    }

    pub async fn namespaces(&self) -> Result<Vec<Namespace>, DbError> {
        let names = match self.client.list_database_names().await {
            Ok(mut names) => {
                names.sort();
                names
            }
            Err(error) => match &self.default_database {
                Some(database) if !is_connection_error(&error) => vec![database.clone()],
                _ => return Err(to_error(error)),
            },
        };
        Ok(names
            .into_iter()
            .map(|name| Namespace {
                name,
                objects: None,
            })
            .collect())
    }

    pub async fn collections(&self, database: &str) -> Result<Vec<DbObject>, DbError> {
        let mut names = self
            .client
            .database(database)
            .list_collection_names()
            .await
            .map_err(to_error)?;
        names.sort();
        Ok(names
            .into_iter()
            .map(|name| DbObject {
                name,
                kind: ObjectKind::Collection,
            })
            .collect())
    }

    pub async fn find(&self, request: FindRequest) -> Result<QueryOutput, DbError> {
        let limit = request.limit.clamp(1, MAX_FIND_LIMIT);
        let collection = self
            .client
            .database(&request.database)
            .collection::<Document>(&request.collection);
        let mut find = collection.find(request.filter).skip(request.skip).limit(limit);
        if let Some(sort) = request.sort {
            find = find.sort(sort);
        }
        let cursor = find.await.map_err(to_error)?;
        let documents: Vec<Document> = cursor.try_collect().await.map_err(to_error)?;
        Ok(documents_to_output(documents, request.skip))
    }
}

pub fn documents_to_output(documents: Vec<Document>, skip: u64) -> QueryOutput {
    let mut columns: Vec<String> = Vec::new();
    for document in &documents {
        for key in document.keys() {
            if !columns.iter().any(|column| column == key) {
                columns.push(key.clone());
            }
        }
    }
    let rows = documents
        .iter()
        .map(|document| {
            columns
                .iter()
                .map(|column| document.get(column).and_then(cell_text))
                .collect()
        })
        .collect();
    let summary = match documents.len() {
        0 => "No documents".to_string(),
        count => format!("Documents {} to {}", skip + 1, skip + count as u64),
    };
    let rendered = documents.into_iter().map(pretty_document).collect();
    QueryOutput {
        columns,
        rows,
        documents: rendered,
        summary,
    }
}

fn cell_text(value: &Bson) -> Option<String> {
    match value {
        Bson::Null | Bson::Undefined => None,
        Bson::String(text) => Some(text.clone()),
        Bson::ObjectId(id) => Some(id.to_hex()),
        Bson::Boolean(flag) => Some(flag.to_string()),
        Bson::Int32(number) => Some(number.to_string()),
        Bson::Int64(number) => Some(number.to_string()),
        Bson::Double(number) => Some(number.to_string()),
        Bson::Decimal128(number) => Some(number.to_string()),
        Bson::DateTime(date) => Some(
            date.try_to_rfc3339_string()
                .unwrap_or_else(|_| date.timestamp_millis().to_string()),
        ),
        other => Some(
            serde_json::to_string(&other.clone().into_relaxed_extjson())
                .unwrap_or_else(|_| other.to_string()),
        ),
    }
}

fn pretty_document(document: Document) -> String {
    let json = Bson::Document(document).into_relaxed_extjson();
    serde_json::to_string_pretty(&json).unwrap_or_default()
}

fn is_connection_error(error: &Error) -> bool {
    matches!(
        *error.kind,
        ErrorKind::Io(_)
            | ErrorKind::ServerSelection { .. }
            | ErrorKind::ConnectionPoolCleared { .. }
            | ErrorKind::DnsResolve { .. }
    )
}

fn server_selection_summary(message: &str) -> String {
    let mut reasons: Vec<String> = Vec::new();
    for server in message.split("Address: ").skip(1) {
        let address = server.split(',').next().unwrap_or_default().trim();
        let reason = server
            .split_once("Error: Kind: ")
            .map(|(_, rest)| rest.split(", labels:").next().unwrap_or(rest).trim())
            .unwrap_or("no response");
        let line = format!("{address}: {reason}");
        if !reasons.contains(&line) {
            reasons.push(line);
        }
    }
    if reasons.is_empty() {
        let summary = message.split(" Topology:").next().unwrap_or(message);
        summary.trim().to_string()
    } else {
        reasons.join("; ")
    }
}

fn to_error(error: Error) -> DbError {
    let connection_lost = is_connection_error(&error);
    let message = match &*error.kind {
        ErrorKind::Command(command) => {
            format!("{} ({})", command.message, command.code_name)
        }
        ErrorKind::Authentication { message, .. } => format!("Authentication failed: {message}"),
        ErrorKind::ServerSelection { message, .. } => {
            format!(
                "The server is not reachable. {}",
                server_selection_summary(message)
            )
        }
        ErrorKind::DnsResolve { message, .. } => {
            format!("The host name does not resolve. {message}")
        }
        ErrorKind::InvalidArgument { message, .. } => message.clone(),
        _ => error.to_string(),
    };
    DbError {
        message,
        connection_lost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mongodb::bson::{DateTime, oid::ObjectId};

    #[test]
    fn server_selection_summary_keeps_the_address_and_the_cause() {
        let message = "Server selection timeout: No available servers. Topology: { Type: Unknown, Servers: [ { Address: 127.0.0.1:27999, Type: Unknown, Error: Kind: I/O error: Connection refused (os error 61), labels: {\"RetryableError\"}, source: None, server response: None } ] }";
        assert_eq!(
            server_selection_summary(message),
            "127.0.0.1:27999: I/O error: Connection refused (os error 61)"
        );
        assert_eq!(
            server_selection_summary("Server selection timeout: No available servers. Topology: { Type: Unknown }"),
            "Server selection timeout: No available servers."
        );
    }

    #[test]
    fn builds_columns_from_the_union_of_keys() {
        let id = ObjectId::parse_str("65f0c0a1b2c3d4e5f6a7b8c9").unwrap();
        let documents = vec![
            doc! {"_id": id, "name": "a", "tags": ["x", "y"]},
            doc! {"_id": 2, "price": 1.5, "name": Bson::Null, "at": DateTime::from_millis(0)},
        ];
        let output = documents_to_output(documents, 10);
        assert_eq!(output.columns, ["_id", "name", "tags", "price", "at"]);
        assert_eq!(
            output.rows[0],
            [
                Some("65f0c0a1b2c3d4e5f6a7b8c9".to_string()),
                Some("a".to_string()),
                Some("[\"x\",\"y\"]".to_string()),
                None,
                None
            ]
        );
        assert_eq!(
            output.rows[1],
            [
                Some("2".to_string()),
                None,
                None,
                Some("1.5".to_string()),
                Some("1970-01-01T00:00:00Z".to_string())
            ]
        );
        assert_eq!(output.summary, "Documents 11 to 12");
        assert!(output.documents[0].contains("\"$oid\": \"65f0c0a1b2c3d4e5f6a7b8c9\""));
    }

    #[test]
    fn reports_an_empty_result() {
        let output = documents_to_output(Vec::new(), 0);
        assert!(output.columns.is_empty());
        assert_eq!(output.summary, "No documents");
    }
}
