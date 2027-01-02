//! Which talk pages were begun by a thread that an erasure has taken since (14 §1.3; 01
//! §5.3; 0126 A86).
//!
//! A talk page is begun by the first record that names it, and takes its title then, from the
//! page it is about. It does not follow that page to another title, so once the page has been
//! moved, only the time it was begun tells where the talk page is. The records of a thread
//! that is erased whole name nothing any more, while the other threads there keep the talk
//! page. So a rebuild begins it where the erased record stands, and all that comes after it
//! finds the talk page there as it did when it was written: the title it has, the pages that
//! wait for that title, what is above and below it, and whether it is deleted.
//!
//! **The `erase` record of a thread says which talk pages its records named**, each with the
//! offset of the first that did ([`Stood::talks`](crate::gone::Stood::talks)). **One from
//! before that says nothing**, and it is told from what an erasure leaves. Talk pages and
//! threads take their IDs from one sequence, in the order of the log, and the `create` that
//! begins a talk page takes its thread's ID just before. So a talk page was begun after the
//! thread with the next lower ID and before the one with the next higher, and a `create`
//! that stands still and names it began it where its thread has the lower ID of the two.
//! Where that leaves several records, the page's own moves say whether it matters which:
//! what it was called at each of them is in its records, and mostly it is one title. Where
//! it is more than one the talk page has none, and is held to be in each of the places it
//! can have been (`places`; `gone::somewhere`).
//!
//! It is read once in a rebuild, at the first record of an erased thread, and never where
//! the views stand: nothing is appended already erased.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use scatter_actors::acl::SetMember;
use scatter_log::record::Record;
use scatter_log_postgres::{PgClient, reads};
use scatter_pages::{PAYLOAD_PAGE, PageOp};
use scatter_threads::{Target, ThreadOp};

use crate::backend::PgCx;
use crate::common::{content, describe, to_jsonb};
use crate::erasure::Erase;
use crate::gone::Named;
use crate::threads::read_record;

/// How many records are read at a time.
const BATCH: u32 = 1_000;

/// A talk page that an erased record began.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Begun {
    /// Its page ID.
    pub(crate) talk: u64,
    /// The page or the user it is about, which another thread there says.
    pub(crate) target: Target,
    /// The offsets of the records that can have begun it, in order: this one and those after
    /// it. It is begun at the first that what it is about was there for.
    pub(crate) by: Vec<u64>,
}

/// The talk pages of a partition that erased records began, by the offset of each record that
/// can have.
#[derive(Debug, Default)]
pub(crate) struct Beginnings {
    /// The size the partition had.
    size: u64,
    at: HashMap<u64, Vec<Begun>>,
}

impl Beginnings {
    /// Reads the thread records of a partition and the records that erased some.
    pub(crate) async fn load(cx: &PgCx, partition: u64, size: u64) -> Result<Self, String> {
        let payloads = [crate::threads::PAYLOAD, crate::erasure::PAYLOAD];
        let mut threads = Threads::default();
        let mut from = 0;
        loop {
            let some = reads::first_of_payloads(cx, partition, &payloads, from, BATCH)
                .await
                .map_err(|e| e.to_string())?;
            let Some(last) = some.last() else { break };
            from = last.header().offset + 1;
            for record in &some {
                threads.read(record)?;
            }
        }
        Ok(Self {
            size,
            at: threads.beginnings(),
        })
    }

    /// Whether they are those of a partition of this size still.
    pub(crate) fn of_size(&self, size: u64) -> bool {
        self.size == size
    }

    /// The talk pages that the record at an offset can have begun.
    pub(crate) fn at(&self, offset: u64) -> &[Begun] {
        self.at.get(&offset).map_or(&[], Vec::as_slice)
    }
}

/// The talk pages a thread record names as it puts the thread there, each with what it is
/// about: on `create` the home and the listings, on `move` and `attach` the one it is put on.
/// The others name one that the thread is on already.
fn named(rec: &scatter_threads::Record) -> Vec<(u64, Target)> {
    let home = |target: &Target| rec.minted.talk.map(|talk| (talk, target.clone()));
    match &rec.op {
        ThreadOp::Create { target, also, .. } => {
            let listed = rec.minted.also.iter().copied().zip(also.iter().cloned());
            home(target).into_iter().chain(listed).collect()
        }
        ThreadOp::Move { target, .. } | ThreadOp::Attach { target } => {
            home(target).into_iter().collect()
        }
        _ => Vec::new(),
    }
}

/// The talk pages a thread's records name, each with the offset of the first that does, for
/// the erasure that is about to take them. `None` where an erasure has taken some already.
pub(crate) fn named_by(records: &[(u64, Record)]) -> Result<Option<Vec<Named>>, String> {
    let mut out = BTreeMap::new();
    for (offset, record) in records {
        let Some(rec) = read_record(record)? else {
            return Ok(None);
        };
        for (talk, _) in named(&rec) {
            out.entry(talk).or_insert(*offset);
        }
    }
    let named = out.into_iter().map(|(id, offset)| Named { id, offset });
    Ok(Some(named.collect()))
}

/// The erasure of a thread whole.
#[derive(Debug, Default)]
struct Taken {
    /// The offset of its `erase` record.
    at: u64,
    /// What that says of the talk pages the thread's records named, if it does.
    talks: Option<Vec<Named>>,
}

/// What the thread records of a partition say, and what is known of those that are erased.
#[derive(Debug, Default)]
struct Threads {
    /// The offset of each thread's first record, by its ID.
    created: BTreeMap<u64, u64>,
    /// The thread of each record without its content that can have named a talk page.
    erased: BTreeMap<u64, u64>,
    /// The threads that were erased whole.
    taken: HashMap<u64, Taken>,
    /// Each talk page that a record that stands names: the offset of the first that does, and
    /// what the talk page is about.
    named: BTreeMap<u64, (u64, Target)>,
}

impl Threads {
    fn read(&mut self, record: &Record) -> Result<(), String> {
        let h = record.header();
        let Some(page) = h.page_id else {
            return Ok(());
        };
        if h.payload_type == crate::erasure::PAYLOAD {
            if let Some(erase) = Erase::read(record)?
                && erase.part_names().iter().any(|p| p == "content")
            {
                let stood = erase
                    .stood
                    .into_iter()
                    .find(|s| s.what == SetMember::Page(page));
                self.took(h.offset, page, stood.and_then(|s| s.talks));
            }
            return Ok(());
        }
        self.created.entry(page).or_insert(h.offset);
        if let Some(rec) = read_record(record)? {
            for (talk, target) in named(&rec) {
                self.named.entry(talk).or_insert((h.offset, target));
            }
        } else if h.logid.is_some() {
            // Every record that names a talk page has a log ID; a post of the first version
            // has none.
            self.erased.insert(h.offset, page);
        }
        Ok(())
    }

    fn took(&mut self, offset: u64, thread: u64, talks: Option<Vec<Named>>) {
        let taken = self.taken.entry(thread).or_insert(Taken {
            at: offset,
            talks: None,
        });
        taken.talks = taken.talks.take().or(talks);
    }

    /// The talk pages that stand still and that an erased record began. One that no record
    /// names any more went with the last thread there and is not begun again.
    fn beginnings(&self) -> HashMap<u64, Vec<Begun>> {
        let mut said: HashMap<u64, u64> = HashMap::new();
        for talk in self.taken.values().flat_map(|t| t.talks.iter().flatten()) {
            let first = said.entry(talk.id).or_insert(talk.offset);
            *first = (*first).min(talk.offset);
        }
        let mut out: HashMap<u64, Vec<Begun>> = HashMap::new();
        for (talk, (offset, target)) in &self.named {
            let known = said.get(talk).map_or(*offset, |said| *offset.min(said));
            let by = self.begun_by(*talk, target, known);
            for (i, at) in by.iter().enumerate().filter(|(_, at)| *at != offset) {
                out.entry(*at).or_default().push(Begun {
                    talk: *talk,
                    target: target.clone(),
                    by: by[i..].to_vec(),
                });
            }
        }
        out
    }

    /// The offsets of the records that can have begun a talk page, in order: `known`, the
    /// first of which it is said that it names it, and before it those of threads whose
    /// `erase` records say nothing.
    fn begun_by(&self, talk: u64, target: &Target, known: u64) -> Vec<u64> {
        let after = self
            .created
            .range(..talk)
            .next_back()
            .map_or(0, |(_, o)| *o);
        let before = self.created.range(talk..).next();
        let before = before.map_or(u64::MAX, |(_, o)| *o);
        // A board is its own talk page, and a `create` has the lower ID next to the talk page
        // it begins.
        if *target == Target::Page(talk) || known <= after {
            return vec![known];
        }
        let unsaid = |thread: &u64| self.taken.get(thread).is_none_or(|t| t.talks.is_none());
        let earlier = self.erased.range(after..before.min(known));
        let earlier: Vec<(&u64, &u64)> = earlier.filter(|(_, t)| unsaid(t)).collect();
        // Where it was begun before `known`, another thread was on it from then to there, and
        // was erased later. Any that could have been is among these.
        let held = |thread: &u64| self.taken.get(thread).is_none_or(|t| t.at > known);
        if earlier.is_empty() || known < before && !earlier.iter().any(|(_, t)| held(t)) {
            return vec![known];
        }
        let known = Some(known).filter(|known| *known < before);
        earlier.iter().map(|(o, _)| **o).chain(known).collect()
    }
}

/// The titles the page had that a talk page is about, at each of the records that can have
/// begun it, where it is more than one: asked at the first of them, when the page's row says
/// what it is called there. `None` where it is known, and of a user and of anything that is
/// no page with a title: those do not move.
pub(crate) async fn places(
    cx: &PgCx,
    tenant: &str,
    partition: u64,
    begun: &Begun,
) -> Result<Option<BTreeSet<(i32, String)>>, String> {
    let (Target::Page(page), [first, later @ ..]) = (&begun.target, begun.by.as_slice()) else {
        return Ok(None);
    };
    if later.is_empty() {
        return Ok(None);
    }
    let id = i64::try_from(*page).map_err(|e| e.to_string())?;
    let Some(row) = cx
        .query_opt(
            "SELECT ns, title FROM view.page WHERE tenant = $1 AND page_id = $2",
            &[&tenant, &id],
        )
        .await
        .map_err(|e| describe(&e))?
    else {
        return Ok(None);
    };
    let key = page.to_string();
    let records = scatter_log_postgres::log::read_by_key_from(cx, partition, &key, *first)
        .await
        .map_err(|e| e.to_string())?;
    let mut moves = Vec::new();
    for (offset, record) in &records {
        if record.header().payload_type == PAYLOAD_PAGE
            && let Some(said) = content(record)?
            && let PageOp::Move { ns, title, .. } = PageOp::from_json(to_jsonb(&said))?
        {
            moves.push((*offset, (ns, title)));
        }
    }
    let now = (row.get(0), row.get(1));
    let titles: BTreeSet<(i32, String)> = begun
        .by
        .iter()
        .map(|by| {
            let last = moves.iter().rev().find(|(offset, _)| offset < by);
            last.map_or(&now, |(_, title)| title).clone()
        })
        .collect();
    Ok(Some(titles).filter(|t| t.len() > 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A log of the threads given, each by its ID and the offset of its first record, where
    /// `erased` are records of one that are erased, and talk page 11, about page 3, is named
    /// at `named` by a record that stands.
    fn threads(created: &[(u64, u64)], erased: &[(u64, u64)], named: u64) -> Threads {
        let mut threads = Threads {
            created: created.iter().copied().collect(),
            erased: erased.iter().copied().collect(),
            ..Threads::default()
        };
        threads.named.insert(11, (named, Target::Page(3)));
        threads
    }

    /// The records that can have begun talk page 11, by where it is begun.
    fn began(threads: &Threads) -> Vec<(u64, Vec<u64>)> {
        let found = threads.beginnings();
        let mut found: Vec<_> = found
            .iter()
            .flat_map(|(at, begun)| begun.iter().map(|b| (*at, b.clone())))
            .inspect(|(at, b)| {
                assert_eq!((b.talk, &b.target, b.by[0]), (11, &Target::Page(3), *at));
            })
            .map(|(at, b)| (at, b.by))
            .collect();
        found.sort();
        found
    }

    /// 01 §5.3 (0126 A86): the `erase` record says which record named a talk page first, and
    /// the first of all is where it was begun, whichever thread's it was. One that no record
    /// names still is not begun.
    #[test]
    fn a_talk_page_is_begun_where_an_erasure_says() {
        let says = |offset| Some(vec![Named { id: 11, offset }, Named { id: 21, offset }]);
        let mut log = threads(
            &[(10, 4), (20, 8), (30, 12)],
            &[(4, 10), (6, 10), (8, 20)],
            12,
        );
        log.took(14, 20, says(8));
        log.took(15, 10, says(4));
        assert_eq!(began(&log), [(4, vec![4])]);
        // An erasure of the same thread again finds nothing to say, and takes nothing back.
        log.took(16, 10, None);
        assert_eq!(began(&log), [(4, vec![4])]);
        // One that names it since a record that stands is not where it was begun.
        let mut log = threads(&[(10, 4), (20, 8)], &[(8, 20)], 4);
        log.took(14, 20, says(8));
        assert_eq!(began(&log), []);
    }

    /// The same of `erase` records that do not say: the talk page's ID tells that it was begun
    /// after thread 10 was and before thread 20, and by one of the records there that are
    /// erased, or by the first that names it still.
    #[test]
    fn a_talk_page_is_begun_between_the_threads_beside_it() {
        // Its thread's first record is the only one there is before the next thread's.
        let mut log = threads(&[(10, 4), (20, 8)], &[(4, 10)], 8);
        log.took(14, 10, None);
        assert_eq!(began(&log), [(4, vec![4])]);
        // Any of the records there can have, one of an older thread too.
        let mut log = threads(&[(5, 2), (10, 4), (20, 8)], &[(2, 5), (4, 10), (6, 5)], 9);
        log.took(14, 10, None);
        log.took(15, 5, None);
        assert_eq!(began(&log), [(4, vec![4, 6]), (6, vec![6])]);
        // One that names it still, before the next thread, can have begun it too: unless the
        // threads that could were all gone when it was written.
        let mut log = threads(&[(10, 4), (20, 8)], &[(4, 10)], 6);
        log.took(14, 10, None);
        assert_eq!(began(&log), [(4, vec![4, 6])]);
        log.taken.clear();
        log.took(5, 10, None);
        assert_eq!(began(&log), []);
        // The `create` of the thread before it began it itself.
        assert_eq!(began(&threads(&[(10, 4)], &[(2, 5)], 4)), []);
    }

    /// An `erase` record that says what it took leaves that thread's other records out, where
    /// another beside it does not say.
    #[test]
    fn a_thread_whose_erasure_says_what_it_named_began_no_other() {
        let mut log = threads(&[(5, 2), (10, 4), (20, 8)], &[(4, 10), (6, 5)], 9);
        log.took(14, 10, Some(Vec::new()));
        log.took(15, 5, None);
        assert_eq!(began(&log), [(6, vec![6])]);
    }

    /// 14 §1.1: a board is its own talk page, which its page's record began.
    #[test]
    fn a_board_is_begun_by_no_thread() {
        let mut log = threads(&[(10, 4), (20, 8)], &[(4, 10)], 8);
        log.named.insert(11, (8, Target::Page(11)));
        log.took(14, 10, None);
        assert_eq!(began(&log), []);
    }
}
