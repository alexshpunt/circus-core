//! Clears the unused parts of the file after a deletion. SQLite clears the last place of a row. But when it divides a full
//! page, an older SQLite leaves a copy of the rows that move to the other page. Such a copy stays until SQLite needs its
//! place. `VACUUM` removes it too, but no chat could write for half a minute in a large file.

use std::{
    collections::HashSet,
    ops::Range,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    page::{self, Overflow, page_number},
    store::{Store, WAIT_FOR_LOCK},
};

/// Has a row while the file can have pieces of deleted chats. `deletions` tells whether another one came meanwhile.
const TABLE: &str = "
    CREATE TABLE unused_to_clear (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        deletions INTEGER NOT NULL
    ) STRICT;
    INSERT INTO unused_to_clear SELECT 1, 1 WHERE EXISTS (SELECT 1 FROM deleted);
";
/// The chats write between two of these changes.
const LONGEST_CHANGE: Duration = Duration::from_millis(10);
const PAUSE: Duration = Duration::from_millis(5);
/// A row can move while the host clears the file, so it looks again until it finds nothing.
const MOST_LOOKS: u32 = 10;
/// The disk can be full.
const TRY_AGAIN: Duration = Duration::from_secs(60 * 60);
/// The first byte of an overflow page is a part of a page number. In a larger file it could look like a b-tree page.
const MOST_PAGES: u32 = 2 << 24;

impl Store {
    /// Whether the file can still have pieces of deleted chats.
    pub fn is_clearing(&self) -> Result<bool> {
        Ok(deletions(&self.database())?.is_some())
    }

    /// The caller does not wait. If the process ends first, the next host goes on.
    pub fn clear_unused_soon(self: &Arc<Self>) {
        let store = self.clone();
        thread::spawn(move || {
            while let Err(error) = store.clear_unused() {
                eprintln!("The file of the history can still have pieces of a deleted chat: {error:#}");
                thread::sleep(TRY_AGAIN);
            }
        });
    }

    /// Several deletions in a short time need it only once.
    pub fn clear_unused(&self) -> Result<()> {
        let _only_one = self.clearing.lock().expect("no code panics while it clears the file");
        while let Some(before) = {
            let database = self.database();
            deletions(&database)?
        } {
            self.forget_words()?;
            Pages::open(self)?.clear()?;
            ensure!(self.empty_log()?, "the log is in use");
            self.database().execute("DELETE FROM unused_to_clear WHERE deletions = ?", [before])?;
        }
        Ok(())
    }
}

pub(super) fn prepare(database: &Connection) -> Result<()> {
    if !database.table_exists(None, "unused_to_clear")? {
        database.execute_batch(TABLE)?;
    }
    Ok(())
}

pub(super) fn clear_after(deletion: &Transaction) -> Result<()> {
    deletion
        .execute("INSERT INTO unused_to_clear VALUES (1, 1) ON CONFLICT DO UPDATE SET deletions = deletions + 1", [])?;
    Ok(())
}

fn deletions(database: &Connection) -> Result<Option<i64>> {
    Ok(database.query_row("SELECT deletions FROM unused_to_clear", [], |row| row.get(0)).optional()?)
}

struct Pages {
    database: Connection,
    usable: usize,
}

/// The pages that belong to no table.
struct Free {
    version: i64,
    /// They list the other ones, and have the number of their entries.
    lists: Vec<(u32, usize)>,
    pages: HashSet<u32>,
}

impl Pages {
    fn open(store: &Store) -> Result<Self> {
        let database = Connection::open(store.path())?;
        database.busy_timeout(WAIT_FOR_LOCK)?;
        database.pragma_update(None, "synchronous", "NORMAL")?;
        let header = read(&database, 1)?;
        let reserved = usize::from(header[20]);
        let has_pointer_maps = page_number(&header, 52) != Some(0);
        ensure!(!has_pointer_maps, "the file has pages of a kind that the host does not know");
        let usable = header.len() - reserved;
        // In larger pages, a place of a row looks like text.
        ensure!(usable <= 4096, "the pages of the file are too large");
        Ok(Self { database, usable })
    }

    fn clear(&mut self) -> Result<()> {
        for _ in 0..MOST_LOOKS {
            let (mut dirty, unknown) = self.look()?;
            if dirty.is_empty() {
                ensure!(unknown == 0, "{unknown} pages are not as the host knows them");
                return Ok(());
            }
            let mut free = None;
            while !dirty.is_empty() {
                self.clear_some(&mut dirty, &mut free)?;
                thread::sleep(PAUSE);
            }
        }
        bail!("the chats write too much")
    }

    /// Reads the whole file as it is at one moment, while the chats go on. Returns the pages with text in their
    /// unused parts, and the number of those that it does not understand.
    fn look(&mut self) -> Result<(Vec<u32>, u32)> {
        let usable = self.usable;
        let moment = self.database.transaction()?;
        let count: u32 = moment.pragma_query_value(None, "page_count", |row| row.get(0))?;
        ensure!(count < MOST_PAGES, "the file is too large");
        let free = Free::read(&moment, usable)?;
        let mut dirty = Vec::new();
        let mut unknown = 0;
        for number in 1..=count {
            match unused(&moment, &free, number, usable)? {
                None => unknown += 1,
                Some(parts) if has_text(&moment, &parts, usable)? => dirty.push(number),
                Some(_) => {}
            }
        }
        Ok((dirty, unknown))
    }

    /// Takes pages from the end of the list for some milliseconds. Each one can be different now, so it reads them again.
    fn clear_some(&mut self, dirty: &mut Vec<u32>, free: &mut Option<Free>) -> Result<()> {
        let change = self.database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let start = Instant::now();
        if free.as_ref().map(|free| free.version) != Some(version(&change)?) {
            *free = Some(Free::read(&change, self.usable)?);
        }
        let free = free.as_ref().expect("it was read before");
        while start.elapsed() < LONGEST_CHANGE
            && let Some(number) = dirty.pop()
        {
            let parts = unused(&change, free, number, self.usable)?.unwrap_or_default();
            for parts in of_each_page(&parts) {
                let number = parts[0].0;
                let mut page = read(&change, number)?;
                for (_, part) in parts {
                    page[part.clone()].fill(0);
                }
                change
                    .prepare_cached("UPDATE sqlite_dbpage SET data = ?2 WHERE pgno = ?1")?
                    .execute(params![number, page])?;
            }
        }
        Ok(change.commit()?)
    }
}

impl Free {
    fn read(database: &Connection, usable: usize) -> Result<Self> {
        let mut free = Self { version: version(database)?, lists: Vec::new(), pages: HashSet::new() };
        let mut next = page_number(&read(database, 1)?, 32).context("the header has no list of free pages")?;
        while next != 0 {
            let list = read(database, next)?;
            let entries = page_number(&list, 4).context("a list of free pages is too short")? as usize;
            ensure!(
                entries <= usable / 4 - 2 && free.lists.len() < MOST_PAGES as usize,
                "a list of free pages is broken"
            );
            free.lists.push((next, entries));
            free.pages.extend((0..entries).filter_map(|index| page_number(&list, 8 + 4 * index)));
            next = page_number(&list, 0).context("a list of free pages is too short")?;
        }
        Ok(free)
    }
}

/// Changes when another connection writes. This one does not change the list of free pages.
fn version(database: &Connection) -> Result<i64> {
    Ok(database.pragma_query_value(None, "data_version", |row| row.get(0))?)
}

/// Some bytes of a page.
type Part = (u32, Range<usize>);

/// The unused parts of the page, and those at the end of its long rows. An overflow page has none of its own, because
/// only the page with the row knows where the row ends. Returns nothing if the page is not as expected.
fn unused(database: &Connection, free: &Free, number: u32, usable: usize) -> Result<Option<Vec<Part>>> {
    if free.pages.contains(&number) {
        return Ok(Some(vec![(number, 0..usable)]));
    }
    if let Some((_, entries)) = free.lists.iter().find(|(list, _)| *list == number) {
        return Ok(Some(vec![(number, 8 + 4 * entries..usable)]));
    }
    let page = read(database, number)?;
    let is_overflow = number != 1 && page[0] < 2;
    if is_overflow {
        return Ok(Some(Vec::new()));
    }
    let Some(layout) = page::layout(&page, number, usable) else { return Ok(None) };
    let mut parts: Vec<_> = layout.unused.into_iter().map(|part| (number, part)).collect();
    for overflow in layout.overflows {
        let Some(end) = end_of(database, &overflow, usable)? else { return Ok(None) };
        parts.push(end);
    }
    Ok(Some(parts))
}

/// The last page of a long row, and the part behind the row.
fn end_of(database: &Connection, row: &Overflow, usable: usize) -> Result<Option<Part>> {
    let mut number = row.first;
    let mut left = row.bytes;
    loop {
        if number == 0 {
            return Ok(None);
        }
        let next = page_number(&read(database, number)?, 0);
        if left <= usable - 4 {
            return Ok((next == Some(0)).then(|| (number, 4 + left..usable)));
        }
        left -= usable - 4;
        number = next.unwrap_or(0);
    }
}

fn has_text(database: &Connection, parts: &[Part], usable: usize) -> Result<bool> {
    for parts in of_each_page(parts) {
        let page = read(database, parts[0].0)?;
        if parts.iter().any(|(_, part)| is_text(&page[part.clone()], usable)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// While the chats write, SQLite leaves places of former rows in the unused parts all the time. Such a place has two
/// bytes, and the first one is small. So two larger bytes next to each other are text.
fn is_text(bytes: &[u8], usable: usize) -> bool {
    bytes.windows(2).any(|pair| pair.iter().all(|byte| usize::from(*byte) > usable >> 8))
}

fn of_each_page(parts: &[Part]) -> impl Iterator<Item = &[Part]> {
    parts.chunk_by(|(one, _), (other, _)| one == other)
}

fn read(database: &Connection, number: u32) -> Result<Vec<u8>> {
    let mut query = database.prepare_cached("SELECT data FROM sqlite_dbpage WHERE pgno = ?")?;
    query.query_row([number], |row| row.get(0)).with_context(|| format!("read page {number} of the history"))
}
