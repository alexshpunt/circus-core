# Work file

`work.sqlite` holds data about the work of agents that is no conversation, such as tasks, memory and permanent agents. It is small and nobody may lose it, so it is apart from the large `history.sqlite` and has backups. It is on this machine only.

A **topic** is one kind of this data. It has its own tables, its own Rust module and its own routes. This module gives it the file, the versions and the news for the windows.

## Add a topic

1. Describe the tables:

   ```rust
   pub const NOTES: Topic = Topic {
       name: "notes",
       steps: &["CREATE TABLE notes (id TEXT PRIMARY KEY, version INTEGER NOT NULL, text TEXT NOT NULL) STRICT;"],
   };
   ```

   A table with records has the columns `id` and `version`. The other columns are yours.
2. Add the topic to the list that [program.rs](../program.rs) gives to `Work::new`.
3. Merge the routes of the topic into the router there. [server/list.rs](../server/list.rs) is an example of such routes. Call the file inside `waiting`, because it can wait for the disk.

To change the tables later, add a step at the end of `steps`. The file remembers how many steps of each topic it has, and the host runs the others when it opens the file. Two rules keep the data of the user:

- Never change or remove a step that is in `develop`.
- A step only adds tables and columns, and a new column has a default. An older host can then use the file of a newer one.

For the same reason, name the columns in each `INSERT`, and do not write a whole row again if you read only a part of it.

## Read

```rust
let text: String = work.read(|database| {
    Ok(database.query_row("SELECT text FROM notes WHERE id = ?", [id], |row| row.get(0))?)
})?;
```

All queries in one `read` see the same state. Give the caller the `version` of each record too: without it, the caller cannot save.

A query over the work and the conversations uses a connection of its own: open `history.sqlite` read-only and `ATTACH` the file `work.sqlite`.

## Write

```rust
// A new record.
let new = work.change(&NOTES, |change| {
    let new = change.add();
    change.execute("INSERT INTO notes (id, version, text) VALUES (?, ?, ?)", params![new.id, new.version, text])?;
    Ok(new)
})?;

// A change of a record that the caller read with the version `from`.
let version = work.change(&NOTES, |change| {
    let version = change.replace("notes", id, from)?;
    change.execute("UPDATE notes SET version = ?, text = ? WHERE id = ?", params![version, text, id])?;
    Ok(version)
})?;
```

- `replace` fails with `Stale` if the record has another version or is gone. Then nothing of the `change` is stored. A route answers with the status 409, and the caller reads the record again and decides what to do.
- To remove a record, call `replace` and then `DELETE`.
- One `change` can write many records. It stores all of them or none.
- A version is a time in microseconds. Compare it only for equality. Do not count with it.
- Do not start an agent or wait for the network inside `read` or `change`: all others wait for the file.

## Tell the windows

`change` does it. After the data is stored, the journal gets a note that each open window receives:

```json
{ "jsonrpc": "2.0", "method": "_circus/work_changed", "params": { "topic": "notes", "ids": ["0197…"] } }
```

`ids` has each record that went through `add` or `replace`. The note has no text of the user, because the journal is no place for it. A window reads these records again with a route of the topic, and a record that is not there any more was removed.

A note without `topic` means that the file is new or came back from a backup. The window then reads everything again. It also does this after each start and after a lost connection.

## Backups and damage

[safe_file.rs](../safe_file.rs) does this for the list of chats and for this file. The first change of a day makes a backup in `work-backups/`, and the newest 7 stay. The host also looks each hour: if the newest backup is from an earlier day and changes came after it, it makes one. So a day without a change has a backup only if the day before left something to keep. A damaged file makes no backup. The host renames a damaged file to `work.sqlite.damaged-<time>` and takes the newest good backup, also while it runs. The changes after that backup are lost. The backups are on the same disk, so they do not help against a lost disk.
