<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/banner-dark.png">
    <img src="docs/banner-light.png" width="1280" alt="The Heimlich logo with the text: A native, fast, minimalist database client for macOS.">
  </picture>
</p>

# Heimlich

Heimlich is a minimalist macOS database client for MongoDB and PostgreSQL. It uses Rust and GPUI.

![The Heimlich window with the connection tree, a SQL tab, and the row detail panel](docs/screenshot.png)

![The Heimlich window with a MongoDB tab, a filter, a sort, and the document as JSON](docs/screenshot-mongodb.png)

![A MongoDB tab in the free text mode, with the result as document trees](docs/screenshot-mongodb-shell.png)

![The collection information tab with the statistics, the indexes, and the validation rules](docs/screenshot-mongodb-indexes.png)

## Features

- Save many connections. Start each connection from a MongoDB URI or a PostgreSQL URI.
- See the connections in a tree. Group the tree by database type, or put the connections in folders.
- Expand a connection to see its databases, schemas, collections, tables, and views.
- Click a connection to connect and to open a query tab.
- Run SQL statements on PostgreSQL.
- Write MongoDB shell statements as free text. Read, insert, update, and delete documents. The editor suggests names while you type.
- Open the filter bar of a MongoDB tab to query with a filter, a projection, a sort, and a limit.
- See MongoDB documents as a table, as document trees, or as JSON.
- Edit one MongoDB document or one PostgreSQL row in the table or in the document tree.
- Select many rows or documents and copy them as a JSON list.
- Select text in a result with the pointer and copy it.
- Copy the name of a sidebar element with `Cmd+C`.
- Go to a connection by its name with `Cmd+K`.
- Go to a collection or a table by its name with `Cmd+P`.
- See the statistics, the indexes, and the validation rules of a MongoDB collection. Create, change, hide, and drop an index.
- See the columns, the indexes, the constraints, and the sizes of a PostgreSQL table.
- Continue to work after a connection loss. Heimlich reconnects automatically.
- Use keyboard shortcuts for the common actions. Change each shortcut on the settings page.
- Import and export the connection list.

## Install

Install the app with Homebrew:

```sh
brew tap isdaniarf/tap
brew install --cask heimlich
```

- The app needs an Apple silicon Mac and macOS 13 or later.
- Homebrew can ask you to trust the tap. Run `brew trust isdaniarf/tap` if it does.
- The app has an ad hoc signature and no notarization. The cask removes the macOS quarantine flag, so Gatekeeper does not block the app.
- Run `brew upgrade --cask heimlich` to update the app. macOS asks for Keychain permission again after an update. See [Keychain permission](#keychain-permission).
- Run `brew uninstall --zap --cask heimlich` to remove the app and its data folder. The passwords stay in the macOS Keychain.

## Requirements

These requirements apply when you build the app from the source.

- macOS. Development used macOS on Apple silicon.
- A recent stable Rust toolchain. Development used Rust 1.98.
- Xcode. Development used Xcode 27.

## Build and run

Run the debug build:

```sh
cargo run
```

Build the app bundle and open it:

```sh
./scripts/bundle.sh
open dist.noindex/Heimlich.app
```

The script gives the bundle an ad hoc signature. macOS asks for Keychain permission again after each new build. See [Keychain permission](#keychain-permission). The folder name ends in `.noindex`, so Spotlight does not show the build as a second Heimlich app.

The bundle uses the app icon `assets/Heimlich.icns`. The SVG files in `assets` are the source of the icon. If you change an SVG file, make the icon again:

```sh
./scripts/icon.sh
```

The icon script needs `rsvg-convert`. Install it with `brew install librsvg`.

## Connections

Press `Cmd+N` and paste a URI. Heimlich moves a password from the URI to the Password field. The Name field and the Category field are optional. The Test button checks the connection before you save it.

URI examples:

```text
mongodb://app@db.example.internal:27017/shop
mongodb+srv://app@cluster0.example.net/shop
postgres://app@db.example.internal:5432/shop?sslmode=require
```

Expand a connection to see its content:

- A MongoDB connection shows its databases. Each database shows its collections.
- A PostgreSQL connection shows its schemas. Each schema shows its tables and its views.
- If a PostgreSQL database has only the `public` schema, Heimlich hides the schema level. The tables and the views then show directly below the connection.

A right-click on a connection shows more commands: Connect or Disconnect, New Query Tab, Refresh Schema, Copy Name, Edit, Duplicate, and Delete.

### Folders

The category of a connection is a path of folders, for example `dev/enterprise`. Group the tree by category to see the folders.

- In the Category field, type a folder name, then press `/` or `Enter`. The name becomes a chip.
- Each chip is one folder level. A category in a file uses `/` between the levels.
- Press `Backspace` at the start of the field to remove the last chip. Click the `×` of a chip to remove that chip.
- A right-click on a connection has **Move to Folder…**.
- A right-click on a folder has **Rename…**. The connections and the sub-folders stay in the folder.
- A folder exists while a connection uses it. To make a folder, move a connection into it.
- A folder shows the number of its connections. A closed folder shows a green dot when one of its connections is open.
- A connection with no category shows below the folders.
- Heimlich remembers which folders and groups are closed.

### Go to a connection

- Press `Cmd+K` to open a text field above the window.
- Type a part of a name. Heimlich shows the connections that match.
- You can also type a folder name or the database type, for example `staging mongo`.
- Use the arrow keys to select a connection. Press `Enter` to open it.
- Heimlich connects, selects the connection in the sidebar, and shows a query tab of the connection.
- The list contains all saved connections. The open connections are first.

### Copy a name from the sidebar

Click a row in the sidebar, then press `Cmd+C`. Heimlich copies the name on the row and shows a message.

- You can copy the name of a connection, a database, a schema, a collection, a table, or a view.
- A click on a collection or a table also opens it. `Cmd+C` copies the name until you click or type in a different place.
- A right-click on a row also has the Copy Name command.

### PostgreSQL `sslmode`

| Value | Effect |
| --- | --- |
| not set, `allow`, `prefer` | Heimlich uses TLS when the server offers TLS. It does not verify the certificate. |
| `disable` | Heimlich does not use TLS. |
| `require` | TLS is necessary. Heimlich does not verify the certificate. |
| `verify-ca` | TLS is necessary. Heimlich verifies the certificate chain. |
| `verify-full` | TLS is necessary. Heimlich verifies the certificate chain and the host name. |

### Passwords

- The connection file contains no passwords.
- The release build keeps all passwords in one item of the macOS Keychain. The item has the service `Heimlich` and the account `passwords`.
- The release build reads the item one time after each start of the app.
- The debug build keeps each password in `secrets.json` in the data folder. The file has mode `0600`.

#### Keychain permission

The app has an ad hoc signature, so macOS identifies each build by the hash of its binary. After an update, macOS sees a different app and asks for permission to read the Keychain item.

- macOS shows two dialogs, one after the other, when Heimlich reads the item for the first time after an update.
- Click "Always Allow" in each dialog. macOS then does not ask again until the next update.
- "Allow" permits one read only. macOS then asks again after the next start of the app.

#### Passwords from version 0.2.0 and earlier versions

Version 0.2.0 and the earlier versions kept one Keychain item for each connection. The account of such an item is the ID of the connection.

- Heimlich moves the password of a connection to the shared item when it reads the password for the first time. macOS asks for permission one last time for each connection.
- Heimlich then removes the old item. macOS can refuse the removal, because an older build made the item. In that condition, Heimlich replaces the password in the old item with a note.
- You can delete an old item in the Keychain Access app.
- Version 0.2.0 and the earlier versions cannot read a password after the move.

## Queries

### Preview pane

Click a row in a result table to see the row as JSON in the preview pane.

- The preview pane shows on the right side of the table or below the table.
- The first button in the pane header moves the pane to the other position. All tabs use the same position.
- The settings page has the same choice. Heimlich saves the position.
- The second button closes the pane. The pane stays closed until you click a row.
- A MongoDB result selects its first document and shows its preview. A PostgreSQL result selects no row.

### Pane sizes

- Drag the line below the query editor to change the height of the editor.
- Drag the line between the table and the preview pane to change the size of the pane.
- All tabs use the same sizes. A size stays the same when you go to a different tab.
- The size of the preview pane also stays the same when you close the pane and open it again.
- The SQL editor and the MongoDB free text editor each have their own height.
- The preview pane has one width for the right side and one height for the bottom side.
- When you change the window size, each pane keeps its proportion.
- Heimlich does not save the sizes. A new start of Heimlich uses the default sizes.

### Selection and copy

- Click a row to select it.
- Hold `Cmd` and click to add a row to the selection or to remove it.
- Hold `Shift` and click to select all rows between the last clicked row and this row.
- Hold `Shift` and press `↑` or `↓` to extend the selection by one row. The opposite arrow makes the selection smaller.
- Press `Cmd+A` to select all rows of the page.
- Press `Cmd+C` to copy the selection. One row gives a JSON object. Two or more rows give a JSON list.
- The status bar shows the number of selected rows. The copy button of the status bar copies the selection.

The selection works in the table and in the document trees. In the JSON view, select text and press `Cmd+C`.

### Status bar

The status bar is at the bottom of a query tab. It shows the connection, the result summary, and the number of selected rows.

- Each button of the status bar stays in the same position at all times.
- A button that does not apply to the current view or selection is dimmed.
- Each tab has a copy button and a pencil button.
- A MongoDB tab also has one button for each result view, an expand button, a collapse button, and the page arrows.

### Text selection

You can select text in the table and in the document trees.

- Drag the pointer on the text to select a part of it. A selection can include many cells or many rows.
- Double-click a word to select the word.
- Triple-click to select the full text of a cell or of a tree row.
- Press `Cmd+C` to copy the selected text. The text of each cell or each tree row goes on its own line.
- If no text is selected, `Cmd+C` copies the selected rows as JSON.
- A click, an arrow key, or a new query removes the text selection.

### Edit a document or a row

You can change a MongoDB document or a PostgreSQL row in the table and in the document trees. Heimlich edits only one document or one row at a time. The JSON view has no editor.

Use one of these methods to start an edit:

- Select one row, then press `Enter` or `Cmd+E`.
- Right-click a row, then select **Edit Document** or **Edit Row**.
- Select one row, then click the pencil button in the status bar.

A bar above the result shows the document or the row that you edit. The bar also shows the number of changes.

Change the values:

- Click a value to change it. As an alternative, press `Enter` again to open the first value.
- Press `Enter` to accept the text of a value. Press `Esc` to discard the text.
- Press `Tab` to go to the next value. Press `Shift+Tab` to go to the previous value.
- Right-click a value and select **Set to Null** to store a null value.
- A changed value has a yellow background.

Save or discard the changes:

- Press `Cmd+S` or click **Save** to write the changes to the server.
- Click **Cancel** to discard the changes.
- If the server refuses a change, the bar shows the error. The edit stays open, so you can correct the value.
- While an edit has changes, you cannot run a query, go to a different page, or edit a different row. Save or cancel first.

The editor cannot add or delete a document or a row.

#### MongoDB documents

Heimlich can edit the documents of these queries:

- A query of the filter bar with an empty Projection field.
- A `find` statement or a `findOne` statement with no projection in the free text mode.

The result of an `aggregate` statement and the result of a query with a projection are read-only.

In the table, each column is a top-level field:

- An object or a list shows as shell text. You can change that text.
- Right-click a value and select **Remove Field** to delete the field.

In the document tree, the document that you edit shows all its fields with these controls:

- Click a field name to rename the field.
- Click the type label of a value to select a different type, for example `Int32` or `Date`.
- Click `+` on the document, on an object, or on a list to add a field or a list item. The new value is null until you type a value.
- Click `×` to remove a field or a list item.

Heimlich uses these rules for the text that you type:

- The text keeps the type of the old value. The text `28` in a number field is a number. The text `28` in a string field is a string.
- If a number does not fit the old number type, Heimlich uses the next larger type: `Int32`, then `Int64`, then `Double`.
- For a null value or a new value, Heimlich reads the text as a shell value, for example `28`, `true`, `ObjectId("…")`, or `{ sku: "TEA-001" }`. Other text becomes a string.
- Use the type label in the document tree to change the type of a value.
- You cannot change the `_id` field.
- You cannot change a field that has a period or a `$` character in its name. Use an update statement in the free text mode.

The save operation sends one `findOneAndUpdate` command:

- The command contains `$set` and `$unset` for the changed fields only.
- The filter contains the `_id` field and the original values of the changed fields.
- If a different client changed one of these fields, the save fails and the document stays the same. Click **Cancel**, then run the query again.

#### PostgreSQL rows

Heimlich can edit the rows of a statement in the form `SELECT * FROM <table>`. The statement can have `WHERE`, `ORDER BY`, `LIMIT`, and `OFFSET` clauses. The table must have a primary key. A click on a table in the tree runs a statement in this form.

These results are read-only:

- The result of a statement with a column list, a table alias, a join, or a group.
- The rows of a view.
- The rows of a table that has no primary key.

Heimlich uses these rules for the text that you type:

- Heimlich sends each new value as text. PostgreSQL converts the text to the type of the column.
- Use the text format of PostgreSQL, for example `t` for a boolean value and `{a,b}` for an array.
- If you delete all the text of a value, Heimlich stores an empty string. Select **Set to NULL** to store NULL.
- You can change a primary key value.

The save operation sends one `UPDATE` statement:

- The statement changes only the columns that you changed.
- The statement finds the row by the original values of the primary key.
- After the save, the row shows the values that the server stored.
- The statement does not compare the other original values. If a different client changed the same column, your value replaces that change.
- If the table no longer has a row with that primary key, the save fails.

### Quick open

- Press `Cmd+P` to open a text field above the window.
- Type a part of a name. Heimlich shows the collections, tables, and views that match.
- Type `database.name` to search in one database or one schema, for example `shop.ord`.
- Use the arrow keys to select a result. Press `Enter` to open it.
- The list contains the objects of the open connections only.

### PostgreSQL

- Type a SQL statement and press `Cmd+Enter`.
- Select text to run only the selection.
- Separate statements with `;`. The tab shows the result of the last statement.
- Press `Cmd+.` to stop a statement.
- Click a table or a view in the tree to see its first 200 rows.
- A result shows a maximum of 5,000 rows. The table shows all values as text.

#### JSON values

The preview pane and the copy command show a `json` value or a `jsonb` value as nested JSON. The values of all other columns show as strings.

- A cell of the table shows the value as text on one line.
- A number in a JSON value keeps its text, for example `1500000.00`.
- A text column that contains JSON text shows as a string.
- Heimlich reads the column types from the server on a second connection. The statement does not run a second time.
- The second connection does not see a temporary table or a `search_path` that you set in the tab. In these conditions, a JSON value shows as a string.

#### Table information

Press `Cmd+I` to open the information tab of a table or a view. The information button at the right end of the query bar does the same. A right-click on a table or a view in the tree shows the same command.

Heimlich finds the table in this sequence:

1. The selected text of the SQL editor.
2. The statement at the cursor of the SQL editor. If that statement has no table, Heimlich uses the nearest statement with a table.
3. The table that is selected in the tree.

The tab shows this information:

- The estimated row count, the table size, the index size, the total size, the column count, and the index count.
- The type, the properties, the default value, and the comment of each column.
- The keys, the properties, the size, and the number of scans of each index.
- The definition of each primary key, unique, foreign key, check, and exclusion constraint.
- "Referenced by": the foreign keys of other tables that refer to the table.
- The definition of a view or a materialized view.

"Open Rows" shows the first 200 rows of the table.

- The row count is an estimate from the last `ANALYZE` or `VACUUM` operation. A table with no estimate shows "—".
- When a statement has two or more tables, Heimlich uses the first table.
- The tab is read-only. Use SQL statements to change a table or an index.

### MongoDB

A MongoDB tab starts in the free text mode. Click a collection in the tree to open it.

The query bar has these elements:

- The Database field.
- The information button. It opens the collection information tab.
- The filter button. It shows or hides the filter bar. `Option+Cmd+M` does the same.
- The Run button.

Each button stays in the same position when the filter bar shows.

#### Free text mode

The tab has a Database field and an editor. Type a statement in MongoDB shell syntax and press `Cmd+Enter`.

```js
db.orders.find({ status: "PAID", total: { $gte: 100 } }).sort({ total: -1 }).limit(20)
db.orders.updateMany({ status: "OPEN" }, { $set: { status: "CANCELLED" } })
db.orders.aggregate([{ $group: { _id: "$status", total: { $sum: "$total" } } }])
```

- Put each statement on its own line, or separate statements with `;`.
- `Cmd+Enter` runs one statement: the statement at the cursor. You do not select the statement first.
- If the cursor is between two statements, Heimlich runs the statement before the cursor.
- Select text to run only the selection. If the selection has two or more statements, the tab shows the result of the last statement.
- The page arrows in the status bar show more documents of the statement that ran last.
- An `aggregate` statement shows a maximum of 1,000 documents on one page.
- An `aggregate` statement that ends with `$out` or `$merge` writes to a collection and shows no documents.
- `use <database>` changes the database. `show dbs` and `show collections` list the names.
- Press `Cmd+.` to stop a statement.
- A statement runs immediately. Heimlich does not ask for a confirmation before `deleteMany`, `drop`, or `dropIndex`.

| Group | Methods |
| --- | --- |
| Read | `find`, `findOne`, `countDocuments`, `estimatedDocumentCount`, `distinct`, `aggregate` |
| After `find` | `sort`, `limit`, `skip`, `project`, `count` |
| Write | `insertOne`, `insertMany`, `updateOne`, `updateMany`, `replaceOne`, `deleteOne`, `deleteMany` |
| Indexes | `getIndexes`, `createIndex`, `dropIndex` |
| Collection | `stats`, `drop` |
| Database | `db.getCollection`, `db.getSiblingDB`, `db.getCollectionNames`, `db.createCollection`, `db.runCommand`, `db.adminCommand`, `db.stats` |

The editor shows suggestions while you type:

- Statements, database names, and collection names.
- Methods, with their parameters.
- Field names. Heimlich reads the field names from the first 100 documents of the collection.
- Query operators such as `$gte`, update operators such as `$set`, and aggregation stages such as `$group`.
- Value helpers such as `ObjectId` and `ISODate`.

Press `Enter` to accept a suggestion. Press `Esc` to close the list. Press `Ctrl+Space` to show the suggestions again.

#### Filter bar

Click the filter button to query a collection with fields. The filter bar is a new row below the query bar, and it replaces the editor.

- The query bar shows the `database.collection` field in place of the Database field.
- The filter bar has four fields: Filter, Projection, Sort, and Limit.
- The Filter field, the Projection field, and the Sort field accept MongoDB shell syntax, for example `{ status: "PAID", total: { $gte: 100 } }`.
- These helpers work: `ObjectId`, `ISODate`, `Date`, `NumberLong`, `NumberInt`, `NumberDecimal`, and `UUID`.
- Press `Enter` in a field to run the query.
- The default limit is 50 documents. The arrows in the status bar go to the next page and the previous page.
- A result with a projection is read-only.

Heimlich moves the query when you show or hide the filter bar:

- When the filter bar shows, one `find` statement in the editor fills the fields.
- When the filter bar hides, the fields become a `db.<collection>.find(...)` statement in the editor.
- Heimlich does not replace a statement that you typed in the editor.

#### Result views

A MongoDB result has three views: the table, the document trees, and JSON.

- Press `Option+Cmd+T` to go to the next view. The status bar has a button for each view.
- The settings page sets the view of a new tab.

Document trees:

- The first document starts expanded. The other documents start collapsed.
- The row of a document shows the `_id` value and the number of fields.
- Press `↑` or `↓` to select the previous document or the next document.
- Press `→` to expand the selected document. Press `←` to collapse it.
- Click the arrow of a document or a field to expand it or to collapse it.
- Double-click the empty part of a row to expand it or to collapse it. A double-click on text selects a word.
- Hold `Option` and click the arrow to expand or collapse all levels below it.
- Press `Option+Cmd+]` to expand all documents fully. Press `Option+Cmd+[` to collapse all documents.
- The status bar has a button for each of these two commands. The buttons are dimmed in the table and in the JSON view.
- A right-click on a tree row shows more commands: Expand Recursively, Collapse Recursively, Copy Value, Copy Field Path, and Copy Document as JSON.

JSON:

- The view shows the documents of the page as one JSON list. You cannot change the text.
- Move the pointer to the line numbers to see the fold arrows. Click an arrow to fold an object or a list.
- Press `Cmd+A` and then `Cmd+C` in the view to copy all documents.

#### Collection information and indexes

Press `Cmd+I` to open the information tab of the collection in the active tab. A right-click on a collection in the tree shows the same command.

- The tab shows the document count, the average document size, the data size, the storage size, the index count, and the index size.
- The index table shows the keys, the properties, the size, and the number of uses of each index.
- "New Index" opens a form for the keys, the name, and the options: unique, sparse, hidden, TTL, and a partial filter.
- The eye button hides an index from the query planner, or shows it again.
- The pencil button changes an index. MongoDB can change `hidden` and an existing TTL value directly. For other changes, Heimlich drops the index and creates it again.
- If the new index is not valid, Heimlich creates the old index again.
- The bin button drops an index. Heimlich asks for a confirmation first.
- The Validation part shows the validator document, the level, and the action. "Save Validation" writes them to the collection.

The `_id_` index has no buttons, because MongoDB does not let you change or drop it.

## Settings

Press `Cmd+,` to open the settings tab.

| Setting | Effect |
| --- | --- |
| Theme | Use the macOS appearance, the light theme, or the dark theme. |
| Preview position | The preview pane shows on the right side of the table or below the table. |
| Result view | A new MongoDB tab shows a table, document trees, or JSON. |
| Documents for each page | Heimlich uses this limit when a query gives no limit. The maximum is 1,000. |

Heimlich saves the settings in `settings.json` in the data folder.

## Connection loss

- Heimlich checks each open connection every 4 seconds.
- After two failed checks, Heimlich shows a banner and stops the query that runs.
- Heimlich then tries to reconnect. The delay between attempts is 1, 2, 4, 8, and 15 seconds, then 30 seconds.
- The banner has a "Try now" button and a "Disconnect" button.
- A failed first connect does not start the automatic attempts. A rejected login does not start them either. Use the "Try again" button.
- Heimlich does not run a stopped query again. Run the query again after the reconnect.

## Keyboard shortcuts

These are the default shortcuts.

| Keys | Action |
| --- | --- |
| `Cmd+N` | New connection |
| `Cmd+K` | Go to a connection |
| `Cmd+P` | Go to a collection or a table |
| `Cmd+,` | Open the settings |
| `Cmd+/` | Show keyboard shortcuts |
| `Cmd+B` | Show or hide the sidebar |
| `Cmd+Shift+G` | Change the grouping |
| `Cmd+Shift+I` | Import connections |
| `Cmd+Shift+E` | Export connections |
| `Cmd+T` | New query tab |
| `Cmd+W` | Close tab |
| `Cmd+}` | Next tab |
| `Cmd+{` | Previous tab |
| `Cmd+1` to `Cmd+9` | Go to a tab |
| `Cmd+Enter` | Run query |
| `Cmd+.` | Stop query |
| `Option+Cmd+M` | Show or hide the MongoDB filter bar |
| `Option+Cmd+T` | Change the result view (table, tree, or JSON) |
| `Option+Cmd+]` | Expand all documents |
| `Option+Cmd+[` | Collapse all documents |
| `Cmd+C` | Copy the selected rows as JSON |
| `Cmd+C` | Copy the selected text, or the name of the selected sidebar element |
| `Cmd+A` | Select all rows |
| `Shift+↑` | Extend the selection up |
| `Shift+↓` | Extend the selection down |
| `Enter` or `Cmd+E` | Edit the selected document or row |
| `Cmd+S` | Save the changes of the document or row |
| `Cmd+I` | Show the collection or table information |
| `Cmd+R` | Refresh the schema |
| `Cmd+Shift+D` | Disconnect |
| `Ctrl+Space` | Show suggestions in the MongoDB editor |

### Change a shortcut

1. Press `Cmd+,` and open the "Keyboard Shortcuts" page.
2. Click "Change" on the row of a command, then press the new keys. `Esc` cancels.
3. Use the buttons on the row to remove the shortcut or to use the default shortcut again.

- A shortcut needs a minimum of one of these keys: `Cmd`, `Ctrl`, or `Option`.
- Heimlich shows a message when a different command already uses the keys.
- "Reset all" gives all commands their default shortcuts.
- You cannot change `Cmd+1` to `Cmd+9`, `Ctrl+Space`, and the `Cmd+C` shortcut of the text selection and the sidebar.

## Import and export

- "Export Connections" in the File menu writes `heimlich-connections.json` without passwords.
- "Export Connections with Passwords" writes the passwords as plain text. Heimlich asks for a confirmation first.
- The export file has mode `0600`.
- "Import Connections" adds the connections from an export file. Heimlich skips a connection that has the same type, name, and URI as a saved connection.

## Data location

| Build | Data folder | Passwords |
| --- | --- | --- |
| Debug | `~/Library/Application Support/Heimlich-Dev` | `secrets.json` in the data folder |
| Release | `~/Library/Application Support/Heimlich` | macOS Keychain |

The data folder contains `connections.json`, `settings.json`, and `sidebar.json`. The file `sidebar.json` holds the closed folders and groups. Set `HEIMLICH_DATA_DIR` to use a different data folder.

## Tests

```sh
cargo test
```

Some tests need a real server. They do nothing when the related variable is not set.

```sh
HEIMLICH_TEST_MONGO_URI="mongodb://127.0.0.1:27017" \
HEIMLICH_TEST_PG_URI="postgres://postgres:secret@127.0.0.1:5432/postgres" \
cargo test
```

Use servers that contain no important data:

- The MongoDB tests write to the databases `heimlich_test_driver`, `heimlich_test_pipeline`, `heimlich_test_edit`, and `heimlich_test_shell`.
- The PostgreSQL tests create and drop the schemas `heimlich_test`, `heimlich_test_edit`, `heimlich_test_info`, and `heimlich_test_json`.
- One PostgreSQL test terminates its own server connections.

The other PostgreSQL tests use a protocol stub, `tests/support/fake_postgres.rs`. The stub needs no server.

One test writes to the login keychain, so `cargo test` skips it. The test uses the service `Heimlich Test` and removes its items. Run it with this command:

```sh
cargo test --lib stores_passwords_in_the_macos_keychain -- --ignored
```

## UI driver

`examples/drive.rs` opens the window off the screen, runs a script, and saves screenshots.

```sh
cargo build --example drive
HEIMLICH_DATA_DIR=/tmp/heimlich-data target/debug/examples/drive script.txt shots
```

A script has one command on each line:

| Command | Effect |
| --- | --- |
| `shot <name>` | Save `<name>.png` in the output folder. |
| `click x y`, `dclick x y`, `tclick x y`, `rclick x y` | Click, double-click, triple-click, or right-click at a position. |
| `drag x1 y1 x2 y2` | Press the left button at the first position, move to the second position, and release the button. |
| `cmdclick x y`, `shiftclick x y`, `altclick x y` | Click with `Cmd`, `Shift`, or `Option` held. |
| `clip` | Print the text of the clipboard. |
| `move x y`, `scroll x y dy` | Move the pointer, or scroll at a position. |
| `key <keys>` | Press keys, for example `key cmd-n`. |
| `type <text>` | Type text in the focused field, one character at a time. |
| `wait <ms>` | Wait in real time. Use this for database work. |
| `advance <ms>` | Move the UI clock. Use this for animations and for the connection check. |
| `theme dark`, `theme light` | Change the theme. |
| `fakepg <port>` | Start the PostgreSQL stub. Use `fakepg` with no port to stop it. |
| `import <path>`, `export <path>`, `export-passwords <path>` | Run the file step of import or export. |
| `sh <command>` | Run a shell command. |

The window is 1280 by 800 points. All positions are in points. The driver saves the clipboard at the start and restores it at the end.

## Release

Make the archive for a release:

```sh
./scripts/release.sh
```

The script builds the bundle and writes `dist.noindex/Heimlich-<version>-<arch>.zip`. It also prints the SHA-256 of the archive.

1. Attach the archive to a GitHub release with the tag `v<version>`.
2. Set the version and the SHA-256 in `Casks/heimlich.rb` in `isdaniarf/homebrew-tap`.

## Limits

- The editor changes one document or one row at a time. It cannot add or delete a document or a row. Use SQL statements or the MongoDB free text mode for these operations.
- The free text mode accepts the methods in the table above. It does not run JavaScript, so variables, loops, and functions do not work.
- A `find` or an `aggregate` statement shows a maximum of 1,000 documents. An `aggregate` statement has no pages.
- The SQL editor has no suggestions.
- The SQL editor runs all statements when no text is selected. Only the MongoDB free text mode runs the statement at the cursor.
- A table cell shows the first 240 characters of a long value, and a tree row shows the first 200 characters. The Copy Value command of a tree row copies the full value.
- Heimlich has no SSH tunnel.
- A statement with no row count, such as `ROLLBACK` or `CREATE TABLE`, shows "OK, 0 rows affected".

## License

Heimlich uses the MIT License. See [LICENSE](LICENSE).
