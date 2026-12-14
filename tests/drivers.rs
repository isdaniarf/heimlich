use std::sync::Arc;
use std::time::Duration;

use heimlich::db::edit::{document_update, row_update, single_table};
use heimlich::db::mongo::Page;
use heimlich::db::mongo_shell::parse_script;
use heimlich::db::postgres::{RelationKind, browse_sql, index_keys, table_index_properties};
use heimlich::db::shell_json::parse_document;
use heimlich::db::{FindRequest, ObjectKind, Session, runtime};
use heimlich::model::{DbKind, strip_password, with_password};
use mongodb::bson::{Document, doc};
use tokio::task::JoinHandle;

mod support {
    pub mod fake_postgres;
}

async fn start_fake_postgres() -> (String, JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(support::fake_postgres::serve(listener));
    (
        format!("postgres://app@127.0.0.1:{port}/app?connect_timeout=3"),
        server,
    )
}

fn mongo_uri() -> Option<String> {
    let uri = std::env::var("HEIMLICH_TEST_MONGO_URI").ok();
    if uri.is_none() {
        eprintln!("skipped: set HEIMLICH_TEST_MONGO_URI to run this test");
    }
    uri
}

fn postgres_uri() -> Option<String> {
    let uri = std::env::var("HEIMLICH_TEST_PG_URI").ok();
    if uri.is_none() {
        eprintln!("skipped: set HEIMLICH_TEST_PG_URI to run this test");
    }
    uri
}

fn find(database: &str, collection: &str, filter: &str, sort: &str, skip: u64, limit: i64) -> FindRequest {
    let sort = parse_document(sort).unwrap();
    FindRequest {
        database: database.to_string(),
        collection: collection.to_string(),
        filter: parse_document(filter).unwrap(),
        projection: None,
        sort: (!sort.is_empty()).then_some(sort),
        skip,
        limit,
    }
}

#[test]
fn mongo_session_lists_and_finds_documents() {
    let Some(uri) = mongo_uri() else { return };
    runtime().block_on(async {
        let database = "heimlich_test_driver";
        let client = mongodb::Client::with_uri_str(&uri).await.unwrap();
        client.database(database).drop().await.unwrap();
        let orders = client.database(database).collection::<Document>("orders");
        let documents: Vec<Document> = (1..=25)
            .map(|n| doc! {"_id": n, "status": if n % 2 == 0 { "PAID" } else { "OPEN" }, "total": n * 10})
            .collect();
        orders.insert_many(documents).await.unwrap();
        client
            .database(database)
            .collection::<Document>("customers")
            .insert_one(doc! {"name": "Ada", "address": {"city": "Jakarta"}})
            .await
            .unwrap();

        let session = Session::connect(DbKind::Mongodb, &uri).await.unwrap();
        assert_eq!(session.kind(), DbKind::Mongodb);
        session.ping().await.unwrap();

        let namespaces = session.namespaces().await.unwrap();
        assert!(namespaces.iter().any(|namespace| namespace.name == database));
        assert!(namespaces.iter().all(|namespace| namespace.objects.is_none()));

        let objects = session.objects(database).await.unwrap();
        let names: Vec<&str> = objects.iter().map(|object| object.name.as_str()).collect();
        assert_eq!(names, ["customers", "orders"]);
        assert!(objects.iter().all(|object| object.kind == ObjectKind::Collection));

        let output = session
            .find(find(database, "orders", "{ status: 'PAID' }", "{ total: -1 }", 2, 5))
            .await
            .unwrap();
        assert_eq!(output.columns, ["_id", "status", "total"]);
        let ids: Vec<&str> = output.rows.iter().map(|row| row[0].as_deref().unwrap()).collect();
        assert_eq!(ids, ["20", "18", "16", "14", "12"]);
        assert_eq!(output.summary, "Documents 3 to 7");
        assert_eq!(output.documents.len(), 5);

        let projected = FindRequest {
            projection: Some(doc! {"total": 1, "_id": 0}),
            ..find(database, "orders", "{ status: 'PAID' }", "{ total: -1 }", 0, 2)
        };
        let output = session.find(projected).await.unwrap();
        assert_eq!(output.columns, ["total"]);
        assert_eq!(output.rows, [[Some("240".to_string())], [Some("220".to_string())]]);

        let output = session
            .find(find(database, "customers", "", "", 0, 50))
            .await
            .unwrap();
        assert_eq!(output.rows.len(), 1);
        let address = output.columns.iter().position(|column| column == "address").unwrap();
        assert_eq!(output.rows[0][address].as_deref(), Some("{\"city\":\"Jakarta\"}"));

        let output = session
            .find(find(database, "missing", "", "", 0, 50))
            .await
            .unwrap();
        assert!(output.rows.is_empty());
        assert_eq!(output.summary, "No documents");

        let error = session
            .find(find(database, "orders", "{ $badOperator: 1 }", "", 0, 5))
            .await
            .unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("$badOperator"), "{error}");

        session.cancel().await;
        client.database(database).drop().await.unwrap();
    });
}

#[test]
fn mongo_session_runs_a_pipeline_statement() {
    let Some(uri) = mongo_uri() else { return };
    runtime().block_on(async {
        let database = "heimlich_test_pipeline";
        let client = mongodb::Client::with_uri_str(&uri).await.unwrap();
        client.database(database).drop().await.unwrap();
        let documents: Vec<Document> = (1..=30)
            .map(|n| doc! {"_id": n, "city": format!("city-{:02}", n % 12), "total": n * 10})
            .collect();
        client
            .database(database)
            .collection::<Document>("orders")
            .insert_many(documents)
            .await
            .unwrap();
        let session = Session::connect(DbKind::Mongodb, &uri).await.unwrap();
        let mongo = session.as_mongo().unwrap();
        let run = async |text: &str| {
            let statements = parse_script(text).unwrap();
            let page = Page { skip: 0, limit: 5 };
            mongo.run_statement(&statements[0], database, page).await
        };

        let output = run(
            "db.orders.aggregate([ { $group: { _id: '$city', total: { $sum: '$total' }, orders: { $sum: 1 } } }, { $sort: { _id: 1 } } ])",
        )
        .await
        .unwrap();
        assert_eq!(output.columns, ["_id", "total", "orders"]);
        assert_eq!(output.rows.len(), 12);
        assert_eq!(output.rows[0][0].as_deref(), Some("city-00"));
        assert_eq!(output.rows[0][1].as_deref(), Some("360"));
        assert_eq!(output.summary, "12 documents");

        let copy = "db.orders.aggregate([ { $match: { total: { $gte: 250 } } }, { $out: 'large_orders' } ])";
        assert!(parse_script(copy).unwrap()[0].changes_schema());
        let output = run(copy).await.unwrap();
        assert!(output.rows.is_empty());
        assert_eq!(output.summary, "The pipeline wrote its result to a collection.");
        let copied = client
            .database(database)
            .collection::<Document>("large_orders")
            .count_documents(doc! {})
            .await
            .unwrap();
        assert_eq!(copied, 6);

        let error = run("db.orders.aggregate([ { $badStage: 1 } ])").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("$badStage"), "{error}");

        client.database(database).drop().await.unwrap();
    });
}

#[test]
fn mongo_session_saves_an_edited_document() {
    let Some(uri) = mongo_uri() else { return };
    runtime().block_on(async {
        let database = "heimlich_test_edit";
        let client = mongodb::Client::with_uri_str(&uri).await.unwrap();
        client.database(database).drop().await.unwrap();
        let orders = client.database(database).collection::<Document>("orders");
        orders
            .insert_one(doc! {
                "_id": 1,
                "status": "OPEN",
                "total": 10,
                "customer": { "name": "Ana" },
                "note": mongodb::bson::Bson::Null,
            })
            .await
            .unwrap();
        let session = Session::connect(DbKind::Mongodb, &uri).await.unwrap();
        let original = session
            .find(find(database, "orders", "", "", 0, 5))
            .await
            .unwrap()
            .bson
            .remove(0);

        let mut draft = original.clone();
        draft.insert("status", "PAID");
        draft.remove("note");
        draft.insert("extra", 5_i64);
        draft.get_document_mut("customer").unwrap().insert("city", "Bandung");
        let plan = document_update(&original, &draft).unwrap().unwrap();
        let saved = session
            .update_document(database, "orders", plan.filter.clone(), plan.update.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            saved,
            doc! {
                "_id": 1,
                "status": "PAID",
                "total": 10,
                "customer": { "name": "Ana", "city": "Bandung" },
                "extra": 5_i64,
            }
        );
        let stale = session
            .update_document(database, "orders", plan.filter, plan.update)
            .await
            .unwrap();
        assert_eq!(stale, None);

        orders
            .update_one(doc! { "_id": 1 }, doc! { "$set": { "total": 99 } })
            .await
            .unwrap();
        let mut draft = saved.clone();
        draft.insert("status", "SHIPPED");
        let plan = document_update(&saved, &draft).unwrap().unwrap();
        let merged = session
            .update_document(database, "orders", plan.filter, plan.update)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(merged.get_str("status"), Ok("SHIPPED"));
        assert_eq!(merged.get_i32("total"), Ok(99));

        let error = session
            .update_document(database, "orders", doc! { "_id": 1 }, doc! { "$rename": { "status": "_id" } })
            .await
            .unwrap_err();
        assert!(!error.connection_lost, "{error}");
        client.database(database).drop().await.unwrap();
    });
}

#[test]
fn mongo_session_runs_statements_and_changes_indexes() {
    let Some(uri) = mongo_uri() else { return };
    runtime().block_on(async {
        let database = "heimlich_test_shell";
        let client = mongodb::Client::with_uri_str(&uri).await.unwrap();
        client.database(database).drop().await.unwrap();
        let session = Session::connect(DbKind::Mongodb, &uri).await.unwrap();
        let mongo = session.as_mongo().unwrap();
        let run = async |text: &str| {
            let statements = parse_script(text).unwrap();
            let page = Page { skip: 0, limit: 50 };
            let mut output = None;
            for statement in &statements {
                output = Some(mongo.run_statement(statement, database, page).await);
            }
            output.unwrap()
        };

        let output = run(
            "db.orders.insertMany([{ _id: 1, status: 'OPEN', total: 10 }, { _id: 2, status: 'PAID', total: 20 }, { _id: 3, status: 'PAID', total: 30, customer: { city: 'Medan' } }])",
        )
        .await
        .unwrap();
        assert_eq!(output.summary, "Inserted 3 documents.");

        let output = run("db.orders.find({ status: 'PAID' }).sort({ total: -1 })").await.unwrap();
        let ids: Vec<&str> = output.rows.iter().map(|row| row[0].as_deref().unwrap()).collect();
        assert_eq!(ids, ["3", "2"]);
        assert_eq!(output.bson.len(), 2);
        assert_eq!(output.summary, "Documents 1 to 2");

        let output = run("db.orders.updateMany({ status: 'PAID' }, { $inc: { total: 1 } })").await.unwrap();
        assert_eq!(output.summary, "Matched 2, modified 2.");

        let output = run("db.orders.aggregate([{ $group: { _id: '$status', total: { $sum: '$total' } } }, { $sort: { _id: 1 } }])")
            .await
            .unwrap();
        assert_eq!(output.columns, ["_id", "total"]);
        let totals: Vec<&str> = output.rows.iter().map(|row| row[1].as_deref().unwrap()).collect();
        assert_eq!(totals, ["10", "52"]);

        let output = run("db.orders.deleteOne({ _id: 1 }); db.orders.countDocuments({})").await.unwrap();
        assert_eq!(output.rows[0][0].as_deref(), Some("2"));

        let output = run("show collections").await.unwrap();
        assert_eq!(output.rows, [[Some("orders".to_string())]]);

        let error = run("db.orders.find({ $badOperator: 1 })").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("$badOperator"), "{error}");

        let fields = mongo.sample_fields(database, "orders").await.unwrap();
        assert_eq!(fields, ["_id", "status", "total", "customer", "customer.city"]);

        let name = mongo.create_index(database, "orders", doc! {"status": 1}, doc! {}).await.unwrap();
        assert_eq!(name, "status_1");
        mongo.modify_index(database, "orders", &name, doc! {"hidden": true}).await.unwrap();
        let details = mongo.collection_details(database, "orders").await.unwrap();
        assert_eq!(details.kind, "collection");
        let index = details.indexes.iter().find(|index| index.name == "status_1").unwrap().clone();
        assert_eq!(index.spec.get_bool("hidden"), Ok(true));
        assert_eq!(heimlich::db::mongo::number(details.stats.get("count")), Some(2));

        let error = mongo
            .replace_index(database, "orders", &index.spec, doc! {"status": "not-a-type"}, doc! {})
            .await
            .unwrap_err();
        assert!(error.message.ends_with("Heimlich created the old index again."), "{error}");
        let name = mongo
            .replace_index(database, "orders", &index.spec, doc! {"status": 1, "total": -1}, doc! {"unique": true})
            .await
            .unwrap();
        assert_eq!(name, "status_1_total_-1");
        let details = mongo.collection_details(database, "orders").await.unwrap();
        let names: Vec<&str> = details.indexes.iter().map(|index| index.name.as_str()).collect();
        assert_eq!(names, ["_id_", "status_1_total_-1"]);
        assert_eq!(details.indexes[1].spec.get_bool("unique"), Ok(true));

        mongo.drop_index(database, "orders", &name).await.unwrap();
        mongo
            .set_validation(database, "orders", doc! {"$jsonSchema": {"required": ["status"]}}, "moderate", "warn")
            .await
            .unwrap();
        let details = mongo.collection_details(database, "orders").await.unwrap();
        assert_eq!(details.indexes.len(), 1);
        assert_eq!(details.options.get_str("validationLevel"), Ok("moderate"));
        assert_eq!(details.options.get_str("validationAction"), Ok("warn"));
        assert!(mongo.collection_details(database, "missing").await.is_err());

        client.database(database).drop().await.unwrap();
    });
}

#[test]
fn mongo_connect_reports_an_unreachable_server_as_a_lost_connection() {
    runtime().block_on(async {
        let uri = "mongodb://127.0.0.1:27999/?serverSelectionTimeoutMS=800&connectTimeoutMS=800";
        let started = std::time::Instant::now();
        let error = Session::connect(DbKind::Mongodb, uri).await.err().unwrap();
        assert!(error.connection_lost, "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(6));
    });
}

#[test]
fn mongo_connect_rejects_a_bad_uri_without_a_retry_flag() {
    runtime().block_on(async {
        let error = Session::connect(DbKind::Mongodb, "mongodb://localhost/?w=notanumber&journal=maybe")
            .await
            .err()
            .unwrap();
        assert!(!error.connection_lost, "{error}");
    });
}

#[test]
fn postgres_connect_reports_an_unreachable_server_as_a_lost_connection() {
    runtime().block_on(async {
        let uri = "postgres://app@127.0.0.1:54999/app?connect_timeout=2";
        let started = std::time::Instant::now();
        let error = Session::connect(DbKind::Postgres, uri).await.err().unwrap();
        assert!(error.connection_lost, "{error}");
        assert!(started.elapsed() < std::time::Duration::from_secs(6));
    });
}

#[test]
fn postgres_connect_rejects_a_bad_uri_without_a_retry_flag() {
    runtime().block_on(async {
        let error = Session::connect(DbKind::Postgres, "postgres://app@localhost/app?sslmode=bogus")
            .await
            .err()
            .unwrap();
        assert!(!error.connection_lost, "{error}");
        let error = Session::connect(DbKind::Postgres, "postgres://app@localhost:notaport/app")
            .await
            .err()
            .unwrap();
        assert!(!error.connection_lost, "{error}");
    });
}

#[test]
fn postgres_session_lists_and_queries_tables() {
    let Some(uri) = postgres_uri() else { return };
    runtime().block_on(async {
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        assert_eq!(session.kind(), DbKind::Postgres);
        session.ping().await.unwrap();

        session
            .run_sql(
                "DROP SCHEMA IF EXISTS heimlich_test CASCADE; \
                 CREATE SCHEMA heimlich_test; \
                 CREATE TABLE heimlich_test.orders (id int PRIMARY KEY, status text, note text); \
                 CREATE VIEW heimlich_test.paid AS SELECT * FROM heimlich_test.orders WHERE status = 'PAID'; \
                 INSERT INTO heimlich_test.orders SELECT n, CASE WHEN n % 2 = 0 THEN 'PAID' ELSE 'OPEN' END, NULL FROM generate_series(1, 25) n;",
            )
            .await
            .unwrap();

        let namespaces = session.namespaces().await.unwrap();
        let schema = namespaces
            .iter()
            .find(|namespace| namespace.name == "heimlich_test")
            .unwrap();
        let objects = schema.objects.as_ref().unwrap();
        assert_eq!(objects.len(), 2);
        assert_eq!(objects[0].name, "orders");
        assert_eq!(objects[0].kind, ObjectKind::Table);
        assert_eq!(objects[1].name, "paid");
        assert_eq!(objects[1].kind, ObjectKind::View);
        assert_eq!(session.objects("heimlich_test").await.unwrap().len(), 2);

        let output = session
            .run_sql("SELECT id, status, note FROM heimlich_test.orders WHERE status = 'PAID' ORDER BY id DESC LIMIT 3")
            .await
            .unwrap();
        assert_eq!(output.columns, ["id", "status", "note"]);
        assert_eq!(output.rows.len(), 3);
        assert_eq!(output.rows[0], [Some("24".to_string()), Some("PAID".to_string()), None]);
        assert_eq!(output.summary, "3 rows");

        let output = session
            .run_sql("SELECT id FROM heimlich_test.orders WHERE false")
            .await
            .unwrap();
        assert_eq!(output.columns, ["id"]);
        assert!(output.rows.is_empty());
        assert_eq!(output.summary, "0 rows");

        let output = session
            .run_sql("UPDATE heimlich_test.orders SET note = 'x' WHERE id <= 4")
            .await
            .unwrap();
        assert_eq!(output.summary, "OK, 4 rows affected");

        let error = session.run_sql("SELECT * FROM heimlich_test.nope").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("does not exist"), "{error}");
        session.ping().await.unwrap();

        let output = session
            .run_sql("SELECT generate_series(1, 6000) AS n")
            .await
            .unwrap();
        assert_eq!(output.rows.len(), heimlich::db::MAX_SQL_ROWS);
        assert_eq!(output.summary, "First 5000 of 6000 rows");

        let session = std::sync::Arc::new(session);
        let running = {
            let session = session.clone();
            tokio::spawn(async move { session.run_sql("SELECT pg_sleep(30)").await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        session.ping().await.unwrap();
        session.cancel().await;
        let error = running.await.unwrap().unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("cancel"), "{error}");

        session.run_sql("DROP SCHEMA heimlich_test CASCADE").await.unwrap();
    });
}

#[test]
fn postgres_session_saves_an_edited_row() {
    let Some(uri) = postgres_uri() else { return };
    runtime().block_on(async {
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        session
            .run_sql(
                "DROP SCHEMA IF EXISTS heimlich_test_edit CASCADE; \
                 CREATE SCHEMA heimlich_test_edit; \
                 CREATE TABLE heimlich_test_edit.orders (id int PRIMARY KEY, status text, total numeric(10,2), tags text[], profile jsonb, placed_at timestamptz, note text); \
                 CREATE TABLE heimlich_test_edit.\"Order Lines\" (order_id int, line int, sku text, PRIMARY KEY (line, order_id)); \
                 CREATE TABLE heimlich_test_edit.log (message text); \
                 CREATE VIEW heimlich_test_edit.open_orders AS SELECT * FROM heimlich_test_edit.orders WHERE status = 'OPEN'; \
                 INSERT INTO heimlich_test_edit.orders VALUES (1, 'OPEN', 10, NULL, NULL, NULL, 'first'), (2, 'OPEN', 20, NULL, NULL, NULL, NULL); \
                 INSERT INTO heimlich_test_edit.\"Order Lines\" VALUES (1, 1, 'TEA'), (1, 2, 'CUP');",
            )
            .await
            .unwrap();

        let key = |table: &'static str| session.primary_key(table);
        assert_eq!(key("heimlich_test_edit.orders").await.unwrap(), ["id"]);
        assert_eq!(
            key("\"heimlich_test_edit\".\"Order Lines\"").await.unwrap(),
            ["line", "order_id"]
        );
        assert!(key("heimlich_test_edit.log").await.unwrap().is_empty());
        assert!(key("heimlich_test_edit.open_orders").await.unwrap().is_empty());
        let error = key("heimlich_test_edit.nope").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");

        let sql = "SELECT * FROM heimlich_test_edit.orders ORDER BY id";
        let table = single_table(sql).unwrap();
        assert_eq!(table, "heimlich_test_edit.orders");
        let output = session.run_sql(sql).await.unwrap();
        let keys = session.primary_key(&table).await.unwrap();
        let original = output.rows[0].clone();
        let mut draft = original.clone();
        draft[1] = Some("PA'ID \\ done".to_string());
        draft[2] = Some("12.5".to_string());
        draft[3] = Some("{a,\"b c\"}".to_string());
        draft[4] = Some("{\"tier\": \"gold\"}".to_string());
        draft[5] = Some("2026-03-01 10:00:00+00".to_string());
        draft[6] = None;
        let statement = row_update(&table, &output.columns, &keys, &original, &draft)
            .unwrap()
            .unwrap();
        let saved = session.update_row(&statement).await.unwrap().unwrap();
        assert_eq!(saved.len(), 7);
        assert_eq!(saved[0].as_deref(), Some("1"));
        assert_eq!(saved[1].as_deref(), Some("PA'ID \\ done"));
        assert_eq!(saved[2].as_deref(), Some("12.50"));
        assert_eq!(saved[3].as_deref(), Some("{a,\"b c\"}"));
        assert_eq!(saved[4].as_deref(), Some("{\"tier\": \"gold\"}"));
        assert!(saved[5].as_deref().is_some_and(|text| text.starts_with("2026-03-01")));
        assert_eq!(saved[6], None);

        let mut renumbered = saved.clone();
        renumbered[0] = Some("7".to_string());
        let statement = row_update(&table, &output.columns, &keys, &saved, &renumbered)
            .unwrap()
            .unwrap();
        let moved = session.update_row(&statement).await.unwrap().unwrap();
        assert_eq!(moved[0].as_deref(), Some("7"));
        assert_eq!(session.update_row(&statement).await.unwrap(), None);

        let mut bad = moved.clone();
        bad[2] = Some("many".to_string());
        let statement = row_update(&table, &output.columns, &keys, &moved, &bad)
            .unwrap()
            .unwrap();
        let error = session.update_row(&statement).await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("numeric"), "{error}");
        session.ping().await.unwrap();

        let lines = "SELECT * FROM \"heimlich_test_edit\".\"Order Lines\" WHERE line = 2";
        let table = single_table(lines).unwrap();
        let output = session.run_sql(lines).await.unwrap();
        let keys = session.primary_key(&table).await.unwrap();
        let original = output.rows[0].clone();
        let mut draft = original.clone();
        draft[2] = Some("MUG".to_string());
        let statement = row_update(&table, &output.columns, &keys, &original, &draft)
            .unwrap()
            .unwrap();
        let saved = session.update_row(&statement).await.unwrap().unwrap();
        assert_eq!(saved, [Some("1".to_string()), Some("2".to_string()), Some("MUG".to_string())]);
        let other = session
            .run_sql("SELECT sku FROM heimlich_test_edit.\"Order Lines\" WHERE line = 1")
            .await
            .unwrap();
        assert_eq!(other.rows[0][0].as_deref(), Some("TEA"));

        session.run_sql("DROP SCHEMA heimlich_test_edit CASCADE").await.unwrap();
    });
}

fn with_database(uri: &str, database: &str) -> String {
    let (base, query) = match uri.split_once('?') {
        Some((base, query)) => (base, format!("?{query}")),
        None => (uri, String::new()),
    };
    let (server, _) = base.rsplit_once('/').unwrap();
    format!("{server}/{database}{query}")
}

#[test]
fn postgres_session_finds_a_terminated_query_connection() {
    let Some(uri) = postgres_uri() else { return };
    runtime().block_on(async {
        let admin = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        let backend_pid = |session: Arc<Session>| async move {
            let output = session.run_sql("SELECT pg_backend_pid()").await.unwrap();
            output.rows[0][0].clone().unwrap()
        };

        let idle = Arc::new(Session::connect(DbKind::Postgres, &uri).await.unwrap());
        let pid = backend_pid(idle.clone()).await;
        let output = admin
            .run_sql(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .unwrap();
        assert_eq!(output.rows[0][0].as_deref(), Some("t"));
        tokio::time::sleep(Duration::from_millis(300)).await;
        let error = idle.ping().await.unwrap_err();
        assert!(error.connection_lost, "{error}");
        let error = idle.run_sql("SELECT 1").await.unwrap_err();
        assert!(error.connection_lost, "{error}");

        let busy = Arc::new(Session::connect(DbKind::Postgres, &uri).await.unwrap());
        let pid = backend_pid(busy.clone()).await;
        let running = {
            let busy = busy.clone();
            tokio::spawn(async move { busy.run_sql("SELECT pg_sleep(30)").await })
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        admin
            .run_sql(&format!("SELECT pg_terminate_backend({pid})"))
            .await
            .unwrap();
        let error = tokio::time::timeout(Duration::from_secs(5), running)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(error.connection_lost, "{error}");
        assert!(error.message.contains("terminating connection"), "{error}");
        admin.ping().await.unwrap();
    });
}

#[test]
fn postgres_connect_reports_a_rejected_login_without_a_retry_flag() {
    let Some(uri) = postgres_uri() else { return };
    runtime().block_on(async {
        let (without_password, _) = strip_password(&uri);
        let wrong_password = with_password(&without_password, Some("heimlich-wrong-password"));
        if let Err(error) = Session::connect(DbKind::Postgres, &wrong_password).await {
            assert!(!error.connection_lost, "{error}");
            assert!(error.message.contains("password authentication failed"), "{error}");
        }

        let unknown_database = with_database(&uri, "heimlich_no_such_database");
        let error = Session::connect(DbKind::Postgres, &unknown_database)
            .await
            .err()
            .unwrap();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("does not exist"), "{error}");
    });
}

#[test]
fn postgres_session_reads_the_catalog_and_result_sets_from_a_protocol_stub() {
    runtime().block_on(async {
        let (uri, _server) = start_fake_postgres().await;
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        assert_eq!(session.kind(), DbKind::Postgres);
        session.ping().await.unwrap();

        let namespaces = session.namespaces().await.unwrap();
        let names: Vec<&str> = namespaces.iter().map(|namespace| namespace.name.as_str()).collect();
        assert_eq!(names, ["public", "reporting"]);
        let public = namespaces[0].objects.as_ref().unwrap();
        let tables: Vec<&str> = public.iter().map(|object| object.name.as_str()).collect();
        assert_eq!(tables, ["customers", "order_totals", "orders"]);
        assert_eq!(public[0].kind, ObjectKind::Table);
        assert_eq!(public[1].kind, ObjectKind::View);
        assert!(namespaces[1].objects.as_ref().unwrap().is_empty());
        assert_eq!(session.objects("public").await.unwrap().len(), 3);

        let output = session.run_sql(&browse_sql("public", "orders", 200)).await.unwrap();
        assert_eq!(output.columns, ["id", "order_no", "status", "total", "note"]);
        assert_eq!(output.rows.len(), 25);
        assert_eq!(output.rows[0][1].as_deref(), Some("ORD-00001"));
        assert_eq!(output.rows[4][4], None);
        assert_eq!(output.summary, "25 rows");

        let output = session.run_sql("SELECT * FROM generate_series(1, 6000)").await.unwrap();
        assert_eq!(output.rows.len(), 5000);
        assert_eq!(output.summary, "First 5000 of 6000 rows");

        let output = session.run_sql("UPDATE orders SET status = 'PAID'").await.unwrap();
        assert!(output.columns.is_empty());
        assert_eq!(output.summary, "OK, 3 rows affected");

        let output = session.run_sql("BEGIN; SELECT * FROM orders").await.unwrap();
        assert_eq!(output.summary, "25 rows (last of 2 statements)");

        let error = session.run_sql("SELECT syntax_error").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("syntax error"), "{error}");
        assert_eq!(session.run_sql("SELECT 1").await.unwrap().summary, "1 row");
    });
}

#[test]
fn postgres_session_finds_the_json_columns_from_a_protocol_stub() {
    runtime().block_on(async {
        let (uri, _server) = start_fake_postgres().await;
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();

        let output = session.run_sql("SELECT * FROM payments").await.unwrap();
        assert_eq!(output.columns, ["id", "payer", "primary_bill_key", "tags", "history"]);
        assert_eq!(output.rows.len(), 3);
        assert_eq!(output.json_columns, [false, false, true, false, true]);

        let output = session.run_sql("BEGIN;\nSELECT * FROM payments;\n").await.unwrap();
        assert_eq!(output.json_columns, [false, false, true, false, true]);

        let output = session.run_sql(&browse_sql("public", "orders", 200)).await.unwrap();
        assert!(output.json_columns.is_empty());

        let output = session.run_sql("SELECT * FROM payments WHERE unprepared").await.unwrap();
        assert_eq!(output.rows.len(), 3);
        assert!(output.json_columns.is_empty());

        let output = session.run_sql("SELECT * FROM payments WHERE other_columns").await.unwrap();
        assert_eq!(output.rows.len(), 3);
        assert!(output.json_columns.is_empty());

        session.ping().await.unwrap();
        assert_eq!(session.namespaces().await.unwrap().len(), 2);
        let output = session.run_sql("SELECT * FROM payments").await.unwrap();
        assert_eq!(output.json_columns, [false, false, true, false, true]);
    });
}

#[test]
fn postgres_session_finds_the_json_columns() {
    let Some(uri) = postgres_uri() else { return };
    runtime().block_on(async {
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        session
            .run_sql(
                "DROP SCHEMA IF EXISTS heimlich_test_json CASCADE; \
                 CREATE SCHEMA heimlich_test_json; \
                 CREATE DOMAIN heimlich_test_json.settings AS jsonb; \
                 CREATE TYPE heimlich_test_json.mood AS ENUM ('ok', 'bad'); \
                 CREATE TABLE heimlich_test_json.payments ( \
                   id int PRIMARY KEY, \
                   payer text, \
                   bill_key jsonb, \
                   raw json, \
                   tags text[], \
                   settings heimlich_test_json.settings, \
                   parts jsonb[], \
                   mood heimlich_test_json.mood); \
                 INSERT INTO heimlich_test_json.payments VALUES \
                   (1, '{\"name\": \"Ana\"}', '{\"key\": \"PHONE_NUMBER\", \"value\": \"085512349999\"}', \
                    '{\"a\":1,  \"b\":[1.50]}', '{}', '{\"dark\": true}', ARRAY['{\"a\": 1}'::jsonb], 'ok'), \
                   (2, 'Budi', NULL, NULL, '{vip}', NULL, NULL, 'bad');",
            )
            .await
            .unwrap();

        let output = session
            .run_sql("SELECT * FROM heimlich_test_json.payments ORDER BY id")
            .await
            .unwrap();
        assert_eq!(output.json_columns, [false, false, true, true, false, true, false, false]);
        assert_eq!(
            output.rows[0][2].as_deref(),
            Some(r#"{"key": "PHONE_NUMBER", "value": "085512349999"}"#)
        );
        assert_eq!(output.rows[0][3].as_deref(), Some(r#"{"a":1,  "b":[1.50]}"#));

        let output = session
            .run_sql(
                "SELECT id, bill_key -> 'key' AS key, bill_key ->> 'key' AS key_text, to_jsonb(payer) AS payer \
                 FROM heimlich_test_json.payments WHERE id = 1",
            )
            .await
            .unwrap();
        assert_eq!(output.rows[0][1].as_deref(), Some(r#""PHONE_NUMBER""#));
        assert_eq!(output.json_columns, [false, true, false, true]);

        let output = session
            .run_sql("SELECT 1 AS n;\nSELECT bill_key FROM heimlich_test_json.payments WHERE id = 1; -- done")
            .await
            .unwrap();
        assert_eq!(output.json_columns, [true]);

        let output = session
            .run_sql("SELECT id, bill_key, tags FROM heimlich_test_json.payments WHERE id = 2")
            .await
            .unwrap();
        assert!(output.json_columns.is_empty());

        let output = session
            .run_sql("SELECT id, payer, tags FROM heimlich_test_json.payments WHERE id = 1")
            .await
            .unwrap();
        assert_eq!(output.json_columns, [false, false, false]);

        let output = session
            .run_sql(
                "UPDATE heimlich_test_json.payments SET id = id + 10 WHERE id = 1 RETURNING id, bill_key",
            )
            .await
            .unwrap();
        assert_eq!(output.rows[0][0].as_deref(), Some("11"));
        assert_eq!(output.json_columns, [false, true]);
        let output = session
            .run_sql("SELECT id FROM heimlich_test_json.payments ORDER BY id")
            .await
            .unwrap();
        assert_eq!(output.rows, [[Some("2".to_string())], [Some("11".to_string())]]);

        session
            .run_sql("SET search_path = heimlich_test_json")
            .await
            .unwrap();
        let output = session.run_sql("SELECT bill_key FROM payments WHERE id = 11").await.unwrap();
        assert_eq!(output.rows.len(), 1);
        assert!(output.json_columns.is_empty());
        session.run_sql("RESET search_path").await.unwrap();

        session
            .run_sql("BEGIN; LOCK TABLE heimlich_test_json.payments IN ACCESS EXCLUSIVE MODE")
            .await
            .unwrap();
        let started = std::time::Instant::now();
        let output = session
            .run_sql("SELECT bill_key FROM heimlich_test_json.payments WHERE id = 11")
            .await
            .unwrap();
        assert_eq!(output.rows.len(), 1);
        assert!(output.json_columns.is_empty());
        assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
        session.ping().await.unwrap();
        assert_eq!(session.run_sql("SELECT 1").await.unwrap().summary, "1 row");
        session.run_sql("ROLLBACK").await.unwrap();

        let output = session
            .run_sql("SELECT bill_key FROM heimlich_test_json.payments WHERE id = 11")
            .await
            .unwrap();
        assert_eq!(output.json_columns, [true]);

        session.run_sql("DROP SCHEMA heimlich_test_json CASCADE").await.unwrap();
    });
}

#[test]
fn postgres_session_reads_the_table_information_from_a_protocol_stub() {
    runtime().block_on(async {
        let (uri, _server) = start_fake_postgres().await;
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();

        let orders = session.table_details(Some("public"), "orders").await.unwrap();
        assert_eq!((orders.schema.as_str(), orders.name.as_str()), ("public", "orders"));
        assert_eq!(orders.kind, RelationKind::Table);
        assert_eq!(orders.comment.as_deref(), Some("The orders of the shop"));
        assert_eq!(orders.rows, Some(25));
        assert_eq!((orders.table_size, orders.index_size, orders.total_size), (Some(16_384), Some(49_152), Some(65_536)));
        assert_eq!(orders.definition, None);
        let names: Vec<&str> = orders.columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(names, ["id", "order_no", "status", "total", "total_cents", "note"]);
        let id = &orders.columns[0];
        assert!(id.not_null && id.identity && id.primary_key && !id.generated);
        assert_eq!(orders.columns[2].default.as_deref(), Some("'OPEN'::text"));
        assert_eq!(orders.columns[3].data_type, "numeric(12,2)");
        assert!(orders.columns[4].generated && !orders.columns[4].not_null);
        assert_eq!(orders.columns[5].comment.as_deref(), Some("A free text note"));
        assert_eq!(orders.indexes.len(), 3);
        assert_eq!(table_index_properties(&orders.indexes[0]), ["primary key"]);
        assert_eq!(table_index_properties(&orders.indexes[1]), ["hash", "partial"]);
        assert_eq!(index_keys(&orders.indexes[1].definition), "(status) WHERE (status = 'OPEN'::text)");
        assert_eq!((orders.indexes[0].size, orders.indexes[0].scans), (Some(16_384), Some(1_240)));
        assert_eq!(orders.constraints.len(), 4);
        assert_eq!(orders.constraints[3].definition, "CHECK (total >= 0::numeric)");
        assert!(orders.references.is_empty());

        let customers = session.table_details(None, "customers").await.unwrap();
        assert_eq!(customers.rows, None);
        assert_eq!(customers.references.len(), 1);
        assert_eq!(customers.references[0].table, "orders");

        let view = session.table_details(Some("public"), "order_totals").await.unwrap();
        assert_eq!(view.kind, RelationKind::View);
        assert_eq!((view.rows, view.table_size, view.total_size), (None, None, None));
        assert!(view.definition.as_deref().is_some_and(|text| text.contains("GROUP BY status")));
        assert_eq!(view.columns.len(), 2);
        assert!(view.indexes.is_empty() && view.constraints.is_empty());

        let error = session.table_details(Some("public"), "missing").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("public.missing"), "{error}");
        session.ping().await.unwrap();
    });
}

#[test]
fn postgres_session_reads_the_table_information() {
    let Some(uri) = postgres_uri() else { return };
    runtime().block_on(async {
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        session
            .run_sql(
                "DROP SCHEMA IF EXISTS heimlich_test_info CASCADE; \
                 CREATE SCHEMA heimlich_test_info; \
                 CREATE TABLE heimlich_test_info.customers (id int PRIMARY KEY, name text NOT NULL); \
                 CREATE TABLE heimlich_test_info.orders ( \
                   id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                   customer_id int NOT NULL REFERENCES heimlich_test_info.customers (id), \
                   status text NOT NULL DEFAULT 'OPEN', \
                   total numeric(12, 2) CHECK (total >= 0), \
                   total_cents bigint GENERATED ALWAYS AS ((total * 100)::bigint) STORED, \
                   note text, \
                   UNIQUE (customer_id, status)); \
                 COMMENT ON TABLE heimlich_test_info.orders IS 'Customer orders'; \
                 COMMENT ON COLUMN heimlich_test_info.orders.note IS 'A free text note'; \
                 CREATE INDEX orders_open ON heimlich_test_info.orders USING hash (status) WHERE status = 'OPEN'; \
                 CREATE VIEW heimlich_test_info.paid AS \
                   SELECT id, total FROM heimlich_test_info.orders WHERE status = 'PAID'; \
                 INSERT INTO heimlich_test_info.customers VALUES (1, 'Ana'); \
                 INSERT INTO heimlich_test_info.orders (customer_id, status, total) VALUES (1, 'OPEN', 12.5); \
                 ANALYZE heimlich_test_info.orders;",
            )
            .await
            .unwrap();

        let orders = session.table_details(Some("heimlich_test_info"), "orders").await.unwrap();
        assert_eq!((orders.schema.as_str(), orders.name.as_str()), ("heimlich_test_info", "orders"));
        assert_eq!(orders.kind, RelationKind::Table);
        assert_eq!(orders.comment.as_deref(), Some("Customer orders"));
        assert_eq!(orders.rows, Some(1));
        assert!(orders.table_size.is_some_and(|size| size > 0), "{:?}", orders.table_size);
        assert!(orders.index_size.is_some_and(|size| size > 0), "{:?}", orders.index_size);
        assert_eq!(
            orders.total_size,
            Some(orders.table_size.unwrap() + orders.index_size.unwrap())
        );
        let names: Vec<&str> = orders.columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(names, ["id", "customer_id", "status", "total", "total_cents", "note"]);
        let column = |name: &str| orders.columns.iter().find(|column| column.name == name).unwrap();
        let id = column("id");
        assert_eq!(id.data_type, "integer");
        assert!(id.identity && id.primary_key && id.not_null && !id.generated);
        assert_eq!(id.default, None);
        assert!(column("customer_id").not_null && !column("customer_id").primary_key);
        assert_eq!(column("status").default.as_deref(), Some("'OPEN'::text"));
        assert_eq!(column("total").data_type, "numeric(12,2)");
        assert!(!column("total").not_null);
        let cents = column("total_cents");
        assert!(cents.generated && !cents.identity);
        assert!(cents.default.as_deref().is_some_and(|text| text.contains("100")), "{:?}", cents.default);
        assert_eq!(column("note").comment.as_deref(), Some("A free text note"));
        assert_eq!(column("status").comment, None);

        let index_names: Vec<&str> = orders.indexes.iter().map(|index| index.name.as_str()).collect();
        assert_eq!(index_names, ["orders_pkey", "orders_customer_id_status_key", "orders_open"]);
        assert_eq!(table_index_properties(&orders.indexes[0]), ["primary key"]);
        assert_eq!(index_keys(&orders.indexes[0].definition), "(id)");
        assert_eq!(table_index_properties(&orders.indexes[1]), ["unique"]);
        assert_eq!(index_keys(&orders.indexes[1].definition), "(customer_id, status)");
        assert_eq!(table_index_properties(&orders.indexes[2]), ["hash", "partial"]);
        assert_eq!(index_keys(&orders.indexes[2].definition), "(status) WHERE (status = 'OPEN'::text)");
        assert!(orders.indexes.iter().all(|index| index.size.is_some() && index.scans.is_some()));

        let definitions: Vec<&str> = orders
            .constraints
            .iter()
            .map(|constraint| constraint.definition.as_str())
            .collect();
        assert_eq!(definitions.len(), 4, "{definitions:?}");
        assert_eq!(definitions[0], "PRIMARY KEY (id)");
        assert_eq!(definitions[1], "UNIQUE (customer_id, status)");
        assert_eq!(definitions[2], "FOREIGN KEY (customer_id) REFERENCES heimlich_test_info.customers(id)");
        assert!(definitions[3].starts_with("CHECK (total >= 0"), "{definitions:?}");
        assert!(orders.references.is_empty());
        assert_eq!(orders.definition, None);

        let customers = session.table_details(Some("heimlich_test_info"), "customers").await.unwrap();
        assert_eq!(customers.references.len(), 1);
        assert_eq!(customers.references[0].name, "orders_customer_id_fkey");
        assert_eq!(customers.references[0].table, "heimlich_test_info.orders");
        assert!(customers.references[0].definition.starts_with("FOREIGN KEY (customer_id) REFERENCES"));

        let view = session.table_details(Some("heimlich_test_info"), "paid").await.unwrap();
        assert_eq!(view.kind, RelationKind::View);
        assert_eq!((view.rows, view.table_size, view.index_size, view.total_size), (None, None, None, None));
        assert!(view.definition.as_deref().is_some_and(|text| text.contains("'PAID'")), "{:?}", view.definition);
        let names: Vec<&str> = view.columns.iter().map(|column| column.name.as_str()).collect();
        assert_eq!(names, ["id", "total"]);
        assert!(view.indexes.is_empty() && view.constraints.is_empty() && view.references.is_empty());

        let catalog = session.table_details(None, "pg_class").await.unwrap();
        assert_eq!((catalog.schema.as_str(), catalog.name.as_str()), ("pg_catalog", "pg_class"));
        assert!(catalog.columns.iter().any(|column| column.name == "relname"));

        let error = session.table_details(None, "orders").await.unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("orders"), "{error}");
        let error = session.table_details(Some("heimlich_test_info"), "missing").await.unwrap_err();
        assert!(error.message.contains("heimlich_test_info.missing"), "{error}");
        session.ping().await.unwrap();

        session.run_sql("DROP SCHEMA heimlich_test_info CASCADE").await.unwrap();
    });
}

#[test]
fn postgres_session_cancels_a_running_statement() {
    runtime().block_on(async {
        let (uri, _server) = start_fake_postgres().await;
        let session = Arc::new(Session::connect(DbKind::Postgres, &uri).await.unwrap());
        let worker = session.clone();
        let query = tokio::spawn(async move { worker.run_sql("SELECT pg_sleep(30)").await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        session.ping().await.unwrap();
        session.cancel().await;
        let error = tokio::time::timeout(Duration::from_secs(5), query)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(!error.connection_lost, "{error}");
        assert!(error.message.contains("canceling statement"), "{error}");
        assert_eq!(session.run_sql("SELECT 1").await.unwrap().summary, "1 row");
    });
}

#[test]
fn postgres_session_reports_a_dropped_connection_as_lost() {
    runtime().block_on(async {
        let (uri, server) = start_fake_postgres().await;
        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        let error = session.run_sql("SELECT drop_connection").await.unwrap_err();
        assert!(error.connection_lost, "{error}");
        let error = session.ping().await.unwrap_err();
        assert!(error.connection_lost, "{error}");

        let session = Session::connect(DbKind::Postgres, &uri).await.unwrap();
        let error = session.run_sql("SELECT admin_shutdown").await.unwrap_err();
        assert!(error.connection_lost, "{error}");

        server.abort();
        let _ = server.await;
        let error = session.ping().await.unwrap_err();
        assert!(error.connection_lost, "{error}");
        let error = Session::connect(DbKind::Postgres, &uri).await.err().unwrap();
        assert!(error.connection_lost, "{error}");
    });
}
