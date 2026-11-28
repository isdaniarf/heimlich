# Heimlich

Heimlich is a minimalist macOS database client for MongoDB and PostgreSQL. It uses Rust and GPUI.

![The Heimlich window with the connection tree, a SQL tab, and the row detail panel](docs/screenshot.png)

![The Heimlich window with a MongoDB tab, a filter, a sort, and the document as JSON](docs/screenshot-mongodb.png)

## Features

- Save many connections. Start each connection from a MongoDB URI or a PostgreSQL URI.
- See the connections in a tree. Group the tree by database type or by your category.
- Expand a connection to see its databases, schemas, collections, tables, and views.
- Click a connection to connect and to open a query tab.
- Run SQL statements on PostgreSQL. Run filter, sort, and limit queries on MongoDB.
- Continue to work after a connection loss. Heimlich reconnects automatically.
- Use keyboard shortcuts for the common actions.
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
- Run `brew upgrade --cask heimlich` to update the app. macOS can ask for Keychain permission again after an update.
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

The script gives the bundle an ad hoc signature. macOS can ask for Keychain permission again after each new build. The folder name ends in `.noindex`, so Spotlight does not show the build as a second Heimlich app.

## Connections

Press `Cmd+N` and paste a URI. Heimlich moves a password from the URI to the Password field. The Name field and the Category field are optional. The Test button checks the connection before you save it.

URI examples:

```text
mongodb://app@db.example.internal:27017/shop
mongodb+srv://app@cluster0.example.net/shop
postgres://app@db.example.internal:5432/shop?sslmode=require
```

A right-click on a connection shows more commands: Connect or Disconnect, New Query Tab, Refresh Schema, Edit, Duplicate, and Delete.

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
- The release build keeps each password in the macOS Keychain, in the service `Heimlich`.
- The debug build keeps each password in `secrets.json` in the data folder. The file has mode `0600`.

## Queries

Click a row in a result to see the row as JSON. Press `Cmd+C` to copy the selected row as JSON.

### PostgreSQL

- Type a SQL statement and press `Cmd+Enter`.
- Select text to run only the selection.
- Separate statements with `;`. The tab shows the result of the last statement.
- Press `Cmd+.` to stop a statement.
- Click a table or a view in the tree to see its first 200 rows.
- A result shows a maximum of 5,000 rows. All values show as text.

### MongoDB

- A MongoDB tab has four fields: `database.collection`, Filter, Sort, and Limit.
- The Filter field and the Sort field accept MongoDB shell syntax, for example `{ status: "PAID", total: { $gte: 100 } }`.
- These helpers work: `ObjectId`, `ISODate`, `Date`, `NumberLong`, `NumberInt`, `NumberDecimal`, and `UUID`.
- The default limit is 50 documents. The arrows in the status bar go to the next page and the previous page.
- Click a collection in the tree to open it.

## Connection loss

- Heimlich checks each open connection every 4 seconds.
- After two failed checks, Heimlich shows a banner and stops the query that runs.
- Heimlich then tries to reconnect. The delay between attempts is 1, 2, 4, 8, and 15 seconds, then 30 seconds.
- The banner has a "Try now" button and a "Disconnect" button.
- A failed first connect does not start the automatic attempts. A rejected login does not start them either. Use the "Try again" button.
- Heimlich does not run a stopped query again. Run the query again after the reconnect.

## Keyboard shortcuts

| Keys | Action |
| --- | --- |
| `Cmd+N` | New connection |
| `Cmd+T` | New query tab |
| `Cmd+W` | Close tab |
| `Cmd+Enter` | Run query |
| `Cmd+.` | Stop query |
| `Cmd+}` | Next tab |
| `Cmd+{` | Previous tab |
| `Cmd+1` to `Cmd+9` | Go to a tab |
| `Cmd+B` | Show or hide the sidebar |
| `Cmd+Shift+G` | Change the grouping |
| `Cmd+R` | Refresh the schema |
| `Cmd+Shift+D` | Disconnect |
| `Cmd+Shift+I` | Import connections |
| `Cmd+Shift+E` | Export connections |
| `Cmd+C` | Copy the selected row as JSON |
| `Cmd+/` | Show keyboard shortcuts |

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

Set `HEIMLICH_DATA_DIR` to use a different data folder.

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

- The MongoDB test writes to the database `heimlich_test_driver`.
- The PostgreSQL tests create and drop the schema `heimlich_test`.
- One PostgreSQL test terminates its own server connections.

The other PostgreSQL tests use a protocol stub, `tests/support/fake_postgres.rs`. The stub needs no server.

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
| `click x y`, `dclick x y`, `rclick x y` | Click, double-click, or right-click at a position. |
| `move x y`, `scroll x y dy` | Move the pointer, or scroll at a position. |
| `key <keys>` | Press keys, for example `key cmd-n`. |
| `type <text>` | Type text in the focused field. |
| `wait <ms>` | Wait in real time. Use this for database work. |
| `advance <ms>` | Move the UI clock. Use this for animations and for the connection check. |
| `theme dark`, `theme light` | Change the theme. |
| `fakepg <port>` | Start the PostgreSQL stub. Use `fakepg` with no port to stop it. |
| `import <path>`, `export <path>`, `export-passwords <path>` | Run the file step of import or export. |
| `sh <command>` | Run a shell command. |

The window is 1280 by 800 points. All positions are in points.

## Release

Make the archive for a release:

```sh
./scripts/release.sh
```

The script builds the bundle and writes `dist.noindex/Heimlich-<version>-<arch>.zip`. It also prints the SHA-256 of the archive.

1. Attach the archive to a GitHub release with the tag `v<version>`.
2. Set the version and the SHA-256 in `Casks/heimlich.rb` in `isdaniarf/homebrew-tap`.

## Limits

- Heimlich shows data. It has no grid editor.
- The MongoDB tab runs `find` queries only. It has no aggregation pipeline.
- Heimlich has no SSH tunnel.
- A statement with no row count, such as `ROLLBACK` or `CREATE TABLE`, shows "OK, 0 rows affected".

## License

Heimlich uses the MIT License. See [LICENSE](LICENSE).
