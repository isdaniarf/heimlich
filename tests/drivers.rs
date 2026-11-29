use std::sync::Arc;
use std::time::Duration;

use heimlich::db::edit::{document_update, row_update, single_table};
use heimlich::db::mongo::Page;
use heimlich::db::mongo_shell::parse_script;
use heimlich::db::postgres::browse_sql;
use heimlich::db::shell_json::{parse_document, parse_pipeline};
use heimlich::db::{AggregateRequest, FindRequest, ObjectKind, Session, runtime};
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
fn mongo_session_runs_a_pipeline_in_pages() {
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
        let aggregate = |pipeline: &str, skip: u64, limit: i64| AggregateRequest {
            database: database.to_string(),
            collection: "orders".to_string(),
            pipeline: parse_pipeline(pipeline).unwrap(),
            skip,
            limit,
        };
        let groups = "[ { $group: { _id: '$city', total: { $sum: '$total' }, orders: { $sum: 1 } } }, { $sort: { _id: 1 } } ]";

        let output = session.aggregate(aggregate(groups, 0, 5)).await.unwrap();
        assert_eq!(output.columns, ["_id", "total", "orders"]);
        let ids: Vec<&str> = output.rows.iter().map(|row| row[0].as_deref().unwrap()).collect();
        assert_eq!(ids, ["city-00", "city-01", "city-02", "city-03", "city-04"]);
        assert_eq!(output.rows[0][1].as_deref(), Some("360"));
        assert_eq!(output.summary, "Documents 1 to 5");

        let output = session.aggregate(aggregate(groups, 10, 5)).await.unwrap();
        let ids: Vec<&str> = output.rows.iter().map(|row| row[0].as_deref().unwrap()).collect();
        assert_eq!(ids, ["city-10", "city-11"]);
        assert_eq!(output.summary, "Documents 11 to 12");
        assert_eq!(output.offset, 10);

        let output = session.aggregate(aggregate("", 0, 50)).await.unwrap();
        assert_eq!(output.rows.len(), 30);

        let copy = "[ { $match: { total: { $gte: 250 } } }, { $out: 'large_orders' } ]";
        let output = session.aggregate(aggregate(copy, 0, 5)).await.unwrap();
        assert!(output.rows.is_empty());
        assert_eq!(output.summary, "The pipeline wrote its result to a collection.");
        let copied = client
            .database(database)
            .collection::<Document>("large_orders")
            .count_documents(doc! {})
            .await
            .unwrap();
        assert_eq!(copied, 6);

        let error = session
            .aggregate(aggregate("[ { $badStage: 1 } ]", 0, 5))
            .await
            .unwrap_err();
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
