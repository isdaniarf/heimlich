use std::time::Duration;

use futures::TryStreamExt as _;
use mongodb::Client;
use mongodb::bson::{Bson, Document, doc};
use mongodb::error::{Error, ErrorKind};
use mongodb::options::{ClientOptions, ReturnDocument};

use super::mongo_shell::{FindSpec, IndexTarget, Op, ShellCommand, Statement, UpdateSpec};
use super::{DbError, DbObject, Namespace, ObjectKind, QueryOutput};
pub use crate::prefs::MAX_FIND_LIMIT;

const SELECTION_TIMEOUT: Duration = Duration::from_secs(8);
const FIELD_SAMPLE_SIZE: i64 = 100;
const MAX_FIELD_DEPTH: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct IndexDetails {
    pub name: String,
    pub spec: Document,
    pub size: Option<i64>,
    pub uses: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CollectionDetails {
    pub kind: String,
    pub options: Document,
    pub stats: Document,
    pub indexes: Vec<IndexDetails>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    pub skip: u64,
    pub limit: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FindRequest {
    pub database: String,
    pub collection: String,
    pub filter: Document,
    pub sort: Option<Document>,
    pub skip: u64,
    pub limit: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AggregateRequest {
    pub database: String,
    pub collection: String,
    pub pipeline: Vec<Document>,
    pub skip: u64,
    pub limit: i64,
}

pub fn writes_collection(pipeline: &[Document]) -> bool {
    pipeline
        .last()
        .is_some_and(|stage| stage.contains_key("$out") || stage.contains_key("$merge"))
}

pub fn paged_pipeline(mut pipeline: Vec<Document>, skip: u64, limit: i64) -> Vec<Document> {
    if writes_collection(&pipeline) {
        return pipeline;
    }
    if skip > 0 {
        pipeline.push(doc! { "$skip": skip as i64 });
    }
    pipeline.push(doc! { "$limit": limit.clamp(1, MAX_FIND_LIMIT) });
    pipeline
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

    pub async fn aggregate(&self, request: AggregateRequest) -> Result<QueryOutput, DbError> {
        let writes = writes_collection(&request.pipeline);
        let pipeline = paged_pipeline(request.pipeline, request.skip, request.limit);
        let collection = self
            .client
            .database(&request.database)
            .collection::<Document>(&request.collection);
        let cursor = collection.aggregate(pipeline).await.map_err(to_error)?;
        let documents: Vec<Document> = cursor.try_collect().await.map_err(to_error)?;
        let mut output = documents_to_output(documents, request.skip);
        if writes {
            output.summary = "The pipeline wrote its result to a collection.".to_string();
        }
        Ok(output)
    }

    pub async fn update_document(
        &self,
        database: &str,
        collection: &str,
        filter: Document,
        update: Document,
    ) -> Result<Option<Document>, DbError> {
        self.client
            .database(database)
            .collection::<Document>(collection)
            .find_one_and_update(filter, update)
            .return_document(ReturnDocument::After)
            .await
            .map_err(to_error)
    }

    pub async fn run_statement(
        &self,
        statement: &Statement,
        database: &str,
        page: Page,
    ) -> Result<QueryOutput, DbError> {
        match statement {
            Statement::Use(name) => Ok(message_output(format!("The database is {name}."))),
            Statement::ShowDatabases => {
                let names = self.namespaces().await?;
                Ok(names_output(names.into_iter().map(|namespace| namespace.name), "database"))
            }
            Statement::ShowCollections => {
                let names = self.collections(required_database(database)?).await?;
                Ok(names_output(names.into_iter().map(|object| object.name), "collection"))
            }
            Statement::Command(command) => self.run_command(command, database, page).await,
        }
    }

    async fn run_command(
        &self,
        command: &ShellCommand,
        database: &str,
        page: Page,
    ) -> Result<QueryOutput, DbError> {
        let database = required_database(command.database.as_deref().unwrap_or(database))?;
        let db = self.client.database(database);
        let Some(name) = command.collection.as_deref() else {
            return match &command.op {
                Op::CollectionNames => {
                    let names = self.collections(database).await?;
                    Ok(names_output(names.into_iter().map(|object| object.name), "collection"))
                }
                Op::CreateCollection { name, options } => {
                    let mut request = doc! { "create": name };
                    request.extend(options.clone());
                    let reply = db.run_command(request).await.map_err(to_error)?;
                    Ok(reply_output(reply, format!("Created the collection {name}.")))
                }
                Op::RunCommand(request) => {
                    let reply = db.run_command(request.clone()).await.map_err(to_error)?;
                    Ok(reply_output(reply, "The command is complete.".to_string()))
                }
                Op::DatabaseStats => {
                    let reply = db.run_command(doc! { "dbStats": 1 }).await.map_err(to_error)?;
                    Ok(reply_output(reply, format!("Statistics of {database}")))
                }
                _ => Err(DbError::new("The statement needs a collection.")),
            };
        };
        let collection = db.collection::<Document>(name);
        match &command.op {
            Op::Find(spec) => self.run_find(&collection, spec, page).await,
            Op::FindOne { filter, projection } => {
                let mut find = collection.find_one(filter.clone());
                if let Some(projection) = projection {
                    find = find.projection(projection.clone());
                }
                let documents: Vec<Document> = find.await.map_err(to_error)?.into_iter().collect();
                Ok(documents_to_output(documents, 0))
            }
            Op::Count { filter } => {
                let count = collection.count_documents(filter.clone()).await.map_err(to_error)?;
                Ok(count_output(count))
            }
            Op::EstimatedCount => {
                let count = collection.estimated_document_count().await.map_err(to_error)?;
                Ok(count_output(count))
            }
            Op::Distinct { field, filter } => {
                let values = collection
                    .distinct(field, filter.clone())
                    .await
                    .map_err(to_error)?;
                let summary = counted(values.len() as u64, "distinct value");
                let documents = values
                    .into_iter()
                    .map(|value| doc! { field.as_str(): value })
                    .collect();
                Ok(documents_output(documents, summary))
            }
            Op::Aggregate { pipeline } => {
                let mut cursor = collection.aggregate(pipeline.clone()).await.map_err(to_error)?;
                let mut documents = Vec::new();
                while documents.len() < MAX_FIND_LIMIT as usize
                    && let Some(document) = cursor.try_next().await.map_err(to_error)?
                {
                    documents.push(document);
                }
                let summary = if documents.len() == MAX_FIND_LIMIT as usize {
                    format!("First {MAX_FIND_LIMIT} documents")
                } else {
                    counted(documents.len() as u64, "document")
                };
                Ok(documents_output(documents, summary))
            }
            Op::InsertOne(document) => {
                let result = collection.insert_one(document.clone()).await.map_err(to_error)?;
                Ok(reply_output(
                    doc! { "acknowledged": true, "insertedId": result.inserted_id },
                    "Inserted 1 document.".to_string(),
                ))
            }
            Op::InsertMany(documents) => {
                if documents.is_empty() {
                    return Err(DbError::new("insertMany needs a minimum of 1 document."));
                }
                let result = collection.insert_many(documents.clone()).await.map_err(to_error)?;
                let mut ids: Vec<(usize, Bson)> = result.inserted_ids.into_iter().collect();
                ids.sort_by_key(|(index, _)| *index);
                let count = ids.len() as u64;
                let ids: Vec<Bson> = ids.into_iter().map(|(_, id)| id).collect();
                Ok(reply_output(
                    doc! { "acknowledged": true, "insertedCount": count as i64, "insertedIds": ids },
                    format!("Inserted {}.", counted(count, "document")),
                ))
            }
            Op::Update {
                filter,
                update,
                many,
                upsert,
            } => {
                let result = match (update, many) {
                    (UpdateSpec::Document(update), true) => {
                        collection.update_many(filter.clone(), update.clone()).upsert(*upsert).await
                    }
                    (UpdateSpec::Document(update), false) => {
                        collection.update_one(filter.clone(), update.clone()).upsert(*upsert).await
                    }
                    (UpdateSpec::Pipeline(update), true) => {
                        collection.update_many(filter.clone(), update.clone()).upsert(*upsert).await
                    }
                    (UpdateSpec::Pipeline(update), false) => {
                        collection.update_one(filter.clone(), update.clone()).upsert(*upsert).await
                    }
                }
                .map_err(to_error)?;
                Ok(update_output(result.matched_count, result.modified_count, result.upserted_id))
            }
            Op::Replace {
                filter,
                replacement,
                upsert,
            } => {
                let result = collection
                    .replace_one(filter.clone(), replacement.clone())
                    .upsert(*upsert)
                    .await
                    .map_err(to_error)?;
                Ok(update_output(result.matched_count, result.modified_count, result.upserted_id))
            }
            Op::Delete { filter, many } => {
                let result = if *many {
                    collection.delete_many(filter.clone()).await
                } else {
                    collection.delete_one(filter.clone()).await
                }
                .map_err(to_error)?;
                Ok(reply_output(
                    doc! { "acknowledged": true, "deletedCount": result.deleted_count as i64 },
                    format!("Deleted {}.", counted(result.deleted_count, "document")),
                ))
            }
            Op::GetIndexes => {
                let indexes = self.index_specs(database, name).await?;
                let summary = counted(indexes.len() as u64, "index");
                Ok(documents_output(indexes, summary))
            }
            Op::CreateIndex { keys, options } => {
                let created = self.create_index(database, name, keys.clone(), options.clone()).await?;
                Ok(message_output(format!("Created the index {created}.")))
            }
            Op::DropIndex(target) => {
                let index: Bson = match target {
                    IndexTarget::Name(name) => name.clone().into(),
                    IndexTarget::Keys(keys) => keys.clone().into(),
                };
                let reply = db
                    .run_command(doc! { "dropIndexes": name, "index": index })
                    .await
                    .map_err(to_error)?;
                Ok(reply_output(reply, "Dropped the index.".to_string()))
            }
            Op::Drop => {
                collection.drop().await.map_err(to_error)?;
                Ok(message_output(format!("Dropped the collection {name}.")))
            }
            Op::Stats => {
                let reply = db.run_command(doc! { "collStats": name }).await.map_err(to_error)?;
                Ok(reply_output(reply, format!("Statistics of {name}")))
            }
            Op::CollectionNames | Op::CreateCollection { .. } | Op::RunCommand(_) | Op::DatabaseStats => {
                Err(DbError::new("The method is not a collection method."))
            }
        }
    }

    async fn run_find(
        &self,
        collection: &mongodb::Collection<Document>,
        spec: &FindSpec,
        page: Page,
    ) -> Result<QueryOutput, DbError> {
        let skip = spec.skip.unwrap_or(0);
        if spec.count {
            let mut count = collection.count_documents(spec.filter.clone());
            if skip > 0 {
                count = count.skip(skip);
            }
            if let Some(limit) = spec.limit.filter(|limit| *limit > 0) {
                count = count.limit(limit as u64);
            }
            return Ok(count_output(count.await.map_err(to_error)?));
        }
        let (skip, limit) = match spec.limit {
            Some(limit) if limit > 0 => (skip, limit.min(MAX_FIND_LIMIT)),
            Some(_) => (skip, MAX_FIND_LIMIT),
            None => (skip + page.skip, page.limit.clamp(1, MAX_FIND_LIMIT)),
        };
        let mut find = collection.find(spec.filter.clone()).skip(skip).limit(limit);
        if let Some(sort) = &spec.sort {
            find = find.sort(sort.clone());
        }
        if let Some(projection) = &spec.projection {
            find = find.projection(projection.clone());
        }
        let cursor = find.await.map_err(to_error)?;
        let documents: Vec<Document> = cursor.try_collect().await.map_err(to_error)?;
        Ok(documents_to_output(documents, skip))
    }

    async fn index_specs(&self, database: &str, collection: &str) -> Result<Vec<Document>, DbError> {
        let cursor = self
            .client
            .database(database)
            .run_cursor_command(doc! { "listIndexes": collection })
            .await
            .map_err(to_error)?;
        cursor.try_collect().await.map_err(to_error)
    }

    pub async fn create_index(
        &self,
        database: &str,
        collection: &str,
        keys: Document,
        options: Document,
    ) -> Result<String, DbError> {
        if keys.is_empty() {
            return Err(DbError::new("The index needs a minimum of 1 key."));
        }
        let name = match options.get_str("name") {
            Ok(name) if !name.trim().is_empty() => name.to_string(),
            _ => default_index_name(&keys),
        };
        let mut index = doc! { "key": keys, "name": name.clone() };
        index.extend(options.into_iter().filter(|(key, _)| key != "name"));
        self.client
            .database(database)
            .run_command(doc! { "createIndexes": collection, "indexes": [index] })
            .await
            .map_err(to_error)?;
        Ok(name)
    }

    pub async fn drop_index(&self, database: &str, collection: &str, name: &str) -> Result<(), DbError> {
        self.client
            .database(database)
            .run_command(doc! { "dropIndexes": collection, "index": name })
            .await
            .map(|_| ())
            .map_err(to_error)
    }

    pub async fn replace_index(
        &self,
        database: &str,
        collection: &str,
        old: &Document,
        keys: Document,
        options: Document,
    ) -> Result<String, DbError> {
        let old_name = old.get_str("name").unwrap_or_default().to_string();
        self.drop_index(database, collection, &old_name).await?;
        let error = match self.create_index(database, collection, keys, options).await {
            Ok(name) => return Ok(name),
            Err(error) => error,
        };
        let mut restore = index_options(old);
        restore.insert("name", old_name);
        let old_keys = old.get_document("key").cloned().unwrap_or_default();
        let note = match self.create_index(database, collection, old_keys, restore).await {
            Ok(_) => "Heimlich created the old index again.",
            Err(_) => "The old index is not available now. Create it again.",
        };
        Err(DbError {
            message: format!("{} {note}", error.message),
            connection_lost: error.connection_lost,
        })
    }

    pub async fn modify_index(
        &self,
        database: &str,
        collection: &str,
        name: &str,
        change: Document,
    ) -> Result<(), DbError> {
        let mut index = doc! { "name": name };
        index.extend(change);
        self.client
            .database(database)
            .run_command(doc! { "collMod": collection, "index": index })
            .await
            .map(|_| ())
            .map_err(to_error)
    }

    pub async fn set_validation(
        &self,
        database: &str,
        collection: &str,
        validator: Document,
        level: &str,
        action: &str,
    ) -> Result<(), DbError> {
        self.client
            .database(database)
            .run_command(doc! {
                "collMod": collection,
                "validator": validator,
                "validationLevel": level,
                "validationAction": action,
            })
            .await
            .map(|_| ())
            .map_err(to_error)
    }

    pub async fn collection_details(
        &self,
        database: &str,
        collection: &str,
    ) -> Result<CollectionDetails, DbError> {
        let db = self.client.database(database);
        let listed: Vec<Document> = db
            .run_cursor_command(doc! { "listCollections": 1, "filter": { "name": collection } })
            .await
            .map_err(to_error)?
            .try_collect()
            .await
            .map_err(to_error)?;
        let entry = listed
            .into_iter()
            .next()
            .ok_or_else(|| DbError::new(format!("The collection {collection} does not exist.")))?;
        let kind = entry.get_str("type").unwrap_or("collection").to_string();
        let options = entry.get_document("options").cloned().unwrap_or_default();
        if kind == "view" {
            return Ok(CollectionDetails {
                kind,
                options,
                ..CollectionDetails::default()
            });
        }
        let specs = self.index_specs(database, collection).await?;
        let stats = match db.run_command(doc! { "collStats": collection }).await {
            Ok(stats) => stats,
            Err(error) if is_connection_error(&error) => return Err(to_error(error)),
            Err(_) => Document::new(),
        };
        let mut uses = Document::new();
        if let Ok(mut cursor) = db
            .collection::<Document>(collection)
            .aggregate([doc! { "$indexStats": {} }])
            .await
        {
            while let Ok(Some(entry)) = cursor.try_next().await {
                if let (Ok(name), Ok(accesses)) = (entry.get_str("name"), entry.get_document("accesses")) {
                    let previous = number(uses.get(name)).unwrap_or(0);
                    let ops = number(accesses.get("ops")).unwrap_or(0);
                    uses.insert(name, previous + ops);
                }
            }
        }
        let sizes = stats.get_document("indexSizes").cloned().unwrap_or_default();
        let indexes = specs
            .into_iter()
            .map(|spec| {
                let name = spec.get_str("name").unwrap_or_default().to_string();
                IndexDetails {
                    size: number(sizes.get(&name)),
                    uses: number(uses.get(&name)),
                    name,
                    spec,
                }
            })
            .collect();
        Ok(CollectionDetails {
            kind,
            options,
            stats,
            indexes,
        })
    }

    pub async fn sample_fields(&self, database: &str, collection: &str) -> Result<Vec<String>, DbError> {
        let cursor = self
            .client
            .database(database)
            .collection::<Document>(collection)
            .find(doc! {})
            .limit(FIELD_SAMPLE_SIZE)
            .await
            .map_err(to_error)?;
        let documents: Vec<Document> = cursor.try_collect().await.map_err(to_error)?;
        Ok(field_paths(&documents))
    }
}

fn required_database(database: &str) -> Result<&str, DbError> {
    match database.trim() {
        "" => Err(DbError::new(
            "Select a database first. Enter the name in the Database field, or run: use <database>.",
        )),
        database => Ok(database),
    }
}

pub fn number(value: Option<&Bson>) -> Option<i64> {
    match value? {
        Bson::Int32(number) => Some(i64::from(*number)),
        Bson::Int64(number) => Some(*number),
        Bson::Double(number) => Some(*number as i64),
        _ => None,
    }
}

fn key_text(value: &Bson) -> String {
    match value {
        Bson::String(text) => text.clone(),
        other => number(Some(other))
            .map(|number| number.to_string())
            .unwrap_or_else(|| other.to_string()),
    }
}

pub fn index_options(spec: &Document) -> Document {
    spec.iter()
        .filter(|(key, _)| !matches!(key.as_str(), "v" | "key" | "ns" | "name" | "background"))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

pub fn keys_label(keys: &Document) -> String {
    keys.iter()
        .map(|(field, direction)| format!("{field}: {}", key_text(direction)))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn compact_json(document: &Document) -> String {
    serde_json::to_string(&Bson::Document(document.clone()).into_relaxed_extjson())
        .unwrap_or_else(|_| "{}".into())
}

#[derive(Clone, Debug, PartialEq)]
pub enum IndexChange {
    Nothing,
    Modify(Document),
    Recreate,
}

fn is_set(value: Option<&Bson>) -> bool {
    !matches!(value, None | Some(Bson::Null) | Some(Bson::Boolean(false)))
}

fn same_value(left: Option<&Bson>, right: Option<&Bson>) -> bool {
    match (is_set(left), is_set(right)) {
        (false, false) => true,
        (true, true) => match (number(left), number(right)) {
            (Some(left), Some(right)) => left == right,
            _ => left == right,
        },
        _ => false,
    }
}

pub fn plan_index_change(old: &Document, keys: &Document, options: &Document) -> IndexChange {
    let old_keys = old.get_document("key").cloned().unwrap_or_default();
    let same_keys = old_keys.len() == keys.len()
        && old_keys
            .iter()
            .zip(keys.iter())
            .all(|((old_field, old_kind), (field, kind))| {
                old_field == field && same_value(Some(old_kind), Some(kind))
            });
    let new_name = options.get_str("name").unwrap_or_default();
    let same_name = new_name.is_empty() || old.get_str("name").is_ok_and(|name| name == new_name);
    if !same_keys || !same_name {
        return IndexChange::Recreate;
    }
    let old_options = index_options(old);
    let adjustable = ["hidden", "expireAfterSeconds"];
    let names: Vec<&String> = old_options
        .keys()
        .chain(options.keys())
        .filter(|name| *name != "name" && !adjustable.contains(&name.as_str()))
        .collect();
    if names
        .iter()
        .any(|name| !same_value(old_options.get(name.as_str()), options.get(name.as_str())))
    {
        return IndexChange::Recreate;
    }
    let mut change = Document::new();
    let hidden = is_set(options.get("hidden"));
    if hidden != is_set(old_options.get("hidden")) {
        change.insert("hidden", hidden);
    }
    let (old_ttl, ttl) = (old_options.get("expireAfterSeconds"), options.get("expireAfterSeconds"));
    if !same_value(old_ttl, ttl) {
        match (number(old_ttl), number(ttl)) {
            (Some(_), Some(seconds)) => {
                change.insert("expireAfterSeconds", seconds);
            }
            _ => return IndexChange::Recreate,
        }
    }
    if change.is_empty() {
        IndexChange::Nothing
    } else {
        IndexChange::Modify(change)
    }
}

pub fn default_index_name(keys: &Document) -> String {
    keys.iter()
        .map(|(field, direction)| format!("{field}_{}", key_text(direction)))
        .collect::<Vec<_>>()
        .join("_")
}

fn counted(count: u64, noun: &str) -> String {
    match (count, noun) {
        (1, noun) => format!("1 {noun}"),
        (count, "index") => format!("{count} indexes"),
        (count, noun) => format!("{count} {noun}s"),
    }
}

fn collect_paths(document: &Document, prefix: &str, depth: usize, paths: &mut Vec<String>) {
    for (key, value) in document {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if !paths.contains(&path) {
            paths.push(path.clone());
        }
        if depth >= MAX_FIELD_DEPTH {
            continue;
        }
        match value {
            Bson::Document(nested) => collect_paths(nested, &path, depth + 1, paths),
            Bson::Array(items) => {
                for item in items {
                    if let Bson::Document(nested) = item {
                        collect_paths(nested, &path, depth + 1, paths);
                    }
                }
            }
            _ => {}
        }
    }
}

pub fn field_paths(documents: &[Document]) -> Vec<String> {
    let mut paths = Vec::new();
    for document in documents {
        collect_paths(document, "", 1, &mut paths);
    }
    paths
}

pub fn documents_output(documents: Vec<Document>, summary: String) -> QueryOutput {
    let mut output = documents_to_output(documents, 0);
    output.summary = summary;
    output
}

fn reply_output(reply: Document, summary: String) -> QueryOutput {
    documents_output(vec![reply], summary)
}

fn message_output(summary: String) -> QueryOutput {
    QueryOutput {
        summary,
        ..QueryOutput::default()
    }
}

fn count_output(count: u64) -> QueryOutput {
    documents_output(vec![doc! { "count": count as i64 }], format!("Count: {count}"))
}

fn names_output(names: impl Iterator<Item = String>, noun: &str) -> QueryOutput {
    let documents: Vec<Document> = names.map(|name| doc! { "name": name }).collect();
    let summary = counted(documents.len() as u64, noun);
    documents_output(documents, summary)
}

fn update_output(matched: u64, modified: u64, upserted_id: Option<Bson>) -> QueryOutput {
    let mut reply = doc! {
        "acknowledged": true,
        "matchedCount": matched as i64,
        "modifiedCount": modified as i64,
    };
    let mut summary = format!("Matched {matched}, modified {modified}.");
    if let Some(id) = upserted_id {
        reply.insert("upsertedId", id);
        summary.push_str(" Inserted 1 document.");
    }
    reply_output(reply, summary)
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
    let rendered = documents.iter().cloned().map(pretty_document).collect();
    QueryOutput {
        columns,
        rows,
        documents: rendered,
        bson: documents,
        offset: skip,
        summary,
    }
}

pub fn cell_text(value: &Bson) -> Option<String> {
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

pub fn pretty_document(document: Document) -> String {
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
    fn adds_the_page_stages_to_a_pipeline() {
        let stages = vec![doc! { "$match": { "status": "PAID" } }];
        assert_eq!(
            paged_pipeline(stages.clone(), 0, 50),
            vec![doc! { "$match": { "status": "PAID" } }, doc! { "$limit": 50_i64 }]
        );
        assert_eq!(
            paged_pipeline(stages.clone(), 100, 5_000),
            vec![
                doc! { "$match": { "status": "PAID" } },
                doc! { "$skip": 100_i64 },
                doc! { "$limit": MAX_FIND_LIMIT },
            ]
        );
        assert_eq!(paged_pipeline(Vec::new(), 0, 10), vec![doc! { "$limit": 10_i64 }]);
        let writer = vec![doc! { "$match": {} }, doc! { "$out": "copy" }];
        assert!(writes_collection(&writer));
        assert!(writes_collection(&[doc! { "$merge": { "into": "copy" } }]));
        assert!(!writes_collection(&stages));
        assert_eq!(paged_pipeline(writer.clone(), 50, 10), writer);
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
    fn collects_field_paths_from_nested_documents() {
        let documents = vec![
            doc! {"_id": 1, "customer": {"name": "a", "address": {"city": "x"}}, "items": [{"sku": "s", "qty": 1}]},
            doc! {"_id": 2, "status": "PAID", "items": [{"sku": "t", "note": "n"}]},
        ];
        assert_eq!(
            field_paths(&documents),
            [
                "_id",
                "customer",
                "customer.name",
                "customer.address",
                "customer.address.city",
                "items",
                "items.sku",
                "items.qty",
                "status",
                "items.note"
            ]
        );
    }

    #[test]
    fn plans_an_index_change() {
        let old = doc! {"v": 2, "key": {"createdAt": 1}, "name": "createdAt_1", "expireAfterSeconds": 3600};
        let keys = doc! {"createdAt": 1};
        assert_eq!(
            plan_index_change(&old, &keys, &doc! {"expireAfterSeconds": 3600_i64}),
            IndexChange::Nothing
        );
        assert_eq!(
            plan_index_change(&old, &keys, &doc! {"expireAfterSeconds": 60, "hidden": true, "name": "createdAt_1"}),
            IndexChange::Modify(doc! {"hidden": true, "expireAfterSeconds": 60_i64})
        );
        assert_eq!(plan_index_change(&old, &keys, &doc! {}), IndexChange::Recreate);
        assert_eq!(
            plan_index_change(&old, &keys, &doc! {"expireAfterSeconds": 3600, "unique": true}),
            IndexChange::Recreate
        );
        assert_eq!(
            plan_index_change(&old, &doc! {"createdAt": -1}, &doc! {"expireAfterSeconds": 3600}),
            IndexChange::Recreate
        );
        assert_eq!(
            plan_index_change(&old, &keys, &doc! {"expireAfterSeconds": 3600, "name": "other"}),
            IndexChange::Recreate
        );
        let plain = doc! {"v": 2, "key": {"a": 1, "b": -1}, "name": "a_1_b_-1", "unique": true, "hidden": true};
        assert_eq!(
            plan_index_change(&plain, &doc! {"a": 1.0, "b": -1}, &doc! {"unique": true, "sparse": false}),
            IndexChange::Modify(doc! {"hidden": false})
        );
        assert_eq!(
            plan_index_change(&plain, &doc! {"b": -1, "a": 1}, &doc! {"unique": true, "hidden": true}),
            IndexChange::Recreate
        );
    }

    #[test]
    fn describes_an_index() {
        let spec = doc! {"v": 2, "key": {"status": 1, "location": "2dsphere"}, "name": "x", "unique": true};
        assert_eq!(index_options(&spec), doc! {"unique": true});
        assert_eq!(keys_label(spec.get_document("key").unwrap()), "status: 1, location: 2dsphere");
        assert_eq!(compact_json(&doc! {"a": {"$gt": 5}}), r#"{"a":{"$gt":5}}"#);
    }

    #[test]
    fn builds_the_default_index_name() {
        assert_eq!(default_index_name(&doc! {"status": 1, "total": -1}), "status_1_total_-1");
        assert_eq!(default_index_name(&doc! {"location": "2dsphere"}), "location_2dsphere");
        assert_eq!(default_index_name(&doc! {"createdAt": 1.0}), "createdAt_1");
    }

    #[test]
    fn keeps_the_documents_for_the_tree_view() {
        let output = documents_to_output(vec![doc! {"a": 1}, doc! {"b": {"c": 2}}], 0);
        assert_eq!(output.bson, vec![doc! {"a": 1}, doc! {"b": {"c": 2}}]);
        let reply = update_output(2, 1, None);
        assert_eq!(reply.summary, "Matched 2, modified 1.");
        assert_eq!(reply.columns, ["acknowledged", "matchedCount", "modifiedCount"]);
    }

    #[test]
    fn reports_an_empty_result() {
        let output = documents_to_output(Vec::new(), 0);
        assert!(output.columns.is_empty());
        assert_eq!(output.summary, "No documents");
    }
}
