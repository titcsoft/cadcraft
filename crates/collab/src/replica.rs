//! A drawing's replica: the Loro document and the "synced" drawing, the drawing as it was when the
//! document last matched it.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use cadcraft_doc::{Block, Common, Drawing, Entity, EntityKind, EntityStore, Handle};
use loro::{LoroMap, LoroValue, ValueOrContainer};

use crate::homes::{self, Homes, Taken};
use crate::link::{Changed, Error, Link, loro};
use crate::order;
use crate::schema::{META, Root, SCHEMA, SCHEMA_KEY, START_KEY, Space, lane, parse_root, table};
use crate::tables::{self, Rows, TABLES, Table, hex, unhex};

/// What an apply changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    pub changed: bool,
    /// Objects others deleted: selections and prompts must let go of them.
    pub removed: Vec<Handle>,
    /// Objects others wrote or deleted.
    pub written: HashSet<Handle>,
}

type Places<K> = HashMap<K, String>;

pub struct Replica {
    link: Link,
    synced: Arc<Drawing>,
    objects: HashMap<Space, Places<Handle>>,
    rows: HashMap<&'static str, Places<String>>,
    /// The document's layouts and blocks ([`homes`]).
    homes: HashMap<&'static str, Homes>,
    /// Layouts and blocks made here and by someone else at once: the document can hold objects of
    /// theirs that no event will name.
    shared: HashSet<Space>,
    /// Layouts and blocks, by table, that show with another name since the last flush.
    behind: BTreeMap<&'static str, BTreeSet<String>>,
    /// Objects whose block can have another name in the document since the last flush.
    unnamed: Vec<(Space, Handle)>,
}

impl std::fmt::Debug for Replica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replica").field("link", &self.link).finish_non_exhaustive()
    }
}

/// The name of the block whose home is `home`.
fn block_key<'a>(d: &'a Drawing, home: &str) -> Option<&'a String> {
    let is = |(k, b): &(&String, &Arc<Block>)| homes::of_block(k, b) == home;
    d.blocks.get_key_value(home).filter(is).or_else(|| d.blocks.iter().find(is)).map(|(k, _)| k)
}

fn store<'a>(d: &'a Drawing, space: &Space) -> Option<&'a EntityStore> {
    match space {
        Space::Model => Some(&d.model),
        Space::Layout(home) => d.layouts.iter().find(|l| homes::of_layout(l) == home.as_str()).map(|l| &l.entities),
        Space::Block(home) => d.blocks.get(block_key(d, home)?).map(|b| &b.entities),
    }
}

fn store_mut<'a>(d: &'a mut Drawing, space: &Space) -> Option<&'a mut EntityStore> {
    match space {
        Space::Model => Some(&mut d.model),
        Space::Layout(home) => {
            let i = d.layouts.iter().position(|l| homes::of_layout(l) == home.as_str())?;
            d.layouts.get_mut(i).map(|l| &mut l.entities)
        }
        Space::Block(home) => {
            let key = block_key(d, home)?.clone();
            d.blocks.get_mut(&key).map(|b| &mut Arc::make_mut(b).entities)
        }
    }
}

/// The table that lists `space`, and its home.
fn listed(space: &Space) -> Option<(&'static str, &str)> {
    match space {
        Space::Model => None,
        Space::Layout(home) => Some((homes::LAYOUTS, home)),
        Space::Block(home) => Some((homes::BLOCKS, home)),
    }
}

fn text(m: &LoroMap, key: &str) -> Option<String> {
    match m.get(key)? {
        ValueOrContainer::Value(LoroValue::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn json<T: serde::Serialize>(v: &T) -> Result<String, Error> {
    serde_json::to_string(v).map_err(|e| Error::Loro(e.to_string()))
}

/// The objects of `new` that `old` does not hold as they are, and those `old` alone holds. Chunks
/// the two share are passed over.
fn compare(old: &EntityStore, new: &EntityStore) -> (Vec<Arc<Entity>>, Vec<Handle>) {
    let chunks = |s: &EntityStore| -> HashSet<*const Arc<Entity>> { s.chunk_slices().map(|(_, c)| c.as_ptr()).collect() };
    let (old_chunks, new_chunks) = (chunks(old), chunks(new));
    let mut was: HashMap<Handle, &Arc<Entity>> = HashMap::new();
    for (_, c) in old.chunk_slices().filter(|(_, c)| !new_chunks.contains(&c.as_ptr())) {
        was.extend(c.iter().map(|e| (e.handle, e)));
    }
    let mut written = Vec::new();
    for (_, c) in new.chunk_slices().filter(|(_, c)| !old_chunks.contains(&c.as_ptr())) {
        for e in c {
            match was.remove(&e.handle) {
                Some(o) if Arc::ptr_eq(o, e) || o == e => {}
                _ => written.push(e.clone()),
            }
        }
    }
    (written, was.into_keys().filter(|h| !new.contains(*h)).collect())
}

/// Where each item of a list stands, to sort it by. One with no place yet (this person made it and
/// has not flushed it) stays after the item it follows.
fn standing<'a, K: Clone + Ord>(list: impl Iterator<Item = (Option<&'a String>, K)>) -> Vec<(String, Option<K>, usize)> {
    let mut last: (String, Option<K>, usize) = (String::new(), None, 0);
    list.map(|(place, key)| {
        last = match place {
            Some(p) => (p.clone(), Some(key), 0),
            None => (std::mem::take(&mut last.0), last.1.take(), last.2 + 1),
        };
        last.clone()
    })
    .collect()
}

/// A row as the document holds it: its place, a space, its record.
fn split_row(text: &str) -> Option<(&str, &str)> {
    text.split_once(' ')
}

impl Replica {
    fn new(link: Link, synced: Arc<Drawing>) -> Replica {
        Replica {
            link,
            synced,
            objects: HashMap::new(),
            rows: HashMap::new(),
            homes: HashMap::new(),
            shared: HashSet::new(),
            behind: BTreeMap::new(),
            unnamed: Vec::new(),
        }
    }

    /// Writes `d` into an empty room. The drawing must take its new handles from
    /// [`Replica::first_handle`] on.
    pub fn seed(link: Link, d: &mut Arc<Drawing>) -> Result<Replica, Error> {
        if !link.version().is_empty() {
            return Err(Error::NotEmpty);
        }
        let meta = link.doc().get_map(META);
        loro(meta.insert(SCHEMA_KEY, i64::from(SCHEMA)))?;
        loro(meta.insert(START_KEY, tables::start(d)))?;
        // A drawing with nothing in it, so that every row and object is written.
        let mut empty = Drawing::default();
        for t in TABLES {
            (t.set)(&mut empty, &Rows::new());
        }
        homes::settle_all(&Drawing { layouts: Vec::new().into(), ..Drawing::default() }, d);
        let mut r = Replica::new(link, Arc::new(empty));
        r.write(d)?;
        r.link.doc().commit();
        Ok(r)
    }

    /// Reads the room's drawing.
    pub fn join(link: Link) -> Result<(Replica, Arc<Drawing>), Error> {
        check_schema(&link)?;
        link.take_changed();
        let mut r = Replica::new(link, Arc::default());
        let d = Arc::new(r.read_all());
        r.synced = d.clone();
        Ok((r, d))
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// The drawing as the document has it.
    pub fn synced(&self) -> &Arc<Drawing> {
        &self.synced
    }

    /// Where this replica's own handles start.
    pub fn first_handle(&self) -> u64 {
        lane(self.link.peer())
    }

    /// Notes in `d` which layouts and blocks were renamed since the last flush or apply, so that
    /// their objects stay where the document keeps them. [`Replica::flush`] does it too.
    pub fn settle_names(&self, d: &mut Arc<Drawing>) {
        if !Arc::ptr_eq(d, &self.synced) {
            homes::settle_all(&self.synced, d);
        }
    }

    /// Writes what `d` changed since the last flush or apply. Returns whether anything did.
    pub fn flush(&mut self, d: &mut Arc<Drawing>) -> Result<bool, Error> {
        if Arc::ptr_eq(d, &self.synced) {
            return Ok(false);
        }
        self.settle_names(d);
        let before = self.link.doc().oplog_vv();
        self.write(d)?;
        self.link.doc().commit();
        Ok(before != self.link.doc().oplog_vv())
    }

    fn write(&mut self, d: &Arc<Drawing>) -> Result<(), Error> {
        let was = std::mem::replace(&mut self.synced, d.clone());
        let mut fresh = Vec::new();
        for space in Space::all(d) {
            if store(&was, &space).is_none() && !self.is_listed(&space) {
                fresh.push(space);
            }
        }
        for t in TABLES {
            if !(t.same)(&was, d) {
                self.write_table(t, &(t.rows)(&was), &(t.rows)(d))?;
            }
        }
        // Names that mean another block than before: what names one changed though it reads the same.
        let mut other = HashSet::new();
        if !tables::table(homes::BLOCKS).is_some_and(|t| (t.same)(&was, d)) {
            let home = |d: &Drawing, k: &String| d.blocks.get(k).map_or_else(|| k.clone(), |b| homes::of_block(k, b).to_string());
            let names = was.blocks.keys().filter(|k| !d.blocks.contains_key(*k)).chain(d.blocks.keys().filter(|k| home(&was, k) != home(d, k)));
            other.extend(names.map(|k| k.to_ascii_lowercase()));
        }
        for space in Space::all(d) {
            let Some(new) = store(d, &space) else { continue };
            let none = EntityStore::default();
            let old = match store(&was, &space) {
                Some(old) => old,
                None => {
                    if fresh.contains(&space) {
                        self.clear_leftovers(&space, new)?;
                    } else {
                        self.shared.insert(space.clone());
                    }
                    &none
                }
            };
            if new.content_token() != old.content_token() || !other.is_empty() {
                self.write_objects(&space, (&was, old), (d, new), &other)?;
            }
        }
        // The objects of a layout or block that is gone go with it.
        for space in Space::all(&was) {
            if store(d, &space).is_none()
                && let Some(gone) = store(&was, &space)
            {
                self.write_objects(&space, (&was, gone), (d, &EntityStore::default()), &other)?;
            }
        }
        if !other.is_empty()
            && let (Some(was), Some(now)) = (homes::names(homes::BLOCKS, &was), homes::names(homes::BLOCKS, d))
        {
            let homes: HashSet<&String> = was.keys().chain(now.keys()).collect();
            let names = homes.into_iter().map(|home| (home.as_str(), was.get(home).map(String::as_str), now.get(home).map(String::as_str)));
            self.unnamed.extend(naming(d, names));
        }
        Ok(())
    }

    /// Whether the document has a layout or block with this home: someone else can have made one
    /// of the same name, which is not in the drawing yet.
    fn is_listed(&self, space: &Space) -> bool {
        let Some((name, home)) = listed(space) else { return true };
        if self.link.doc().get_map(space.shape()).is_empty() {
            return false;
        }
        self.link.doc().get_map(table(name)).get(home).is_some()
    }

    /// Someone who deleted a layout or block does not delete what others put into it meanwhile.
    /// Nobody sees those objects then, and a new layout or block of that name starts without them.
    fn clear_leftovers(&self, space: &Space, new: &EntityStore) -> Result<(), Error> {
        let shapes = self.link.doc().get_map(space.shape());
        let left: Vec<String> = shapes.keys().map(|k| k.to_string()).filter(|k| unhex(k).is_none_or(|h| !new.contains(h))).collect();
        for key in left {
            loro(shapes.delete(&key))?;
        }
        Ok(())
    }

    fn write_table(&mut self, t: &'static Table, old: &Rows, new: &Rows) -> Result<(), Error> {
        let map = self.link.doc().get_map(table(t.name));
        let places = self.rows.entry(t.name).or_default();
        let was: HashMap<&str, &str> = old.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let keys: Vec<&str> = new.iter().map(|(k, _)| k.as_str()).collect();
        let moved = order::assign(&keys, |k| was.contains_key(k).then(|| places.get(*k)).flatten().map(String::as_str));
        let moved: HashMap<usize, String> = moved.into_iter().collect();
        for (i, (key, record)) in new.iter().enumerate() {
            let to = moved.get(&i);
            if to.is_none() && was.get(key.as_str()) == Some(&record.as_str()) {
                continue;
            }
            if let Some(to) = to {
                places.insert(key.clone(), to.clone());
            }
            let place = places.get(key).map(String::as_str).unwrap_or_default();
            let record = self.homes.get(t.name).map_or(Cow::Borrowed(record.as_str()), |h| h.as_wanted(t.name, key, record));
            loro(map.insert(key, format!("{place} {record}")))?;
        }
        let kept: HashSet<&str> = keys.into_iter().collect();
        for key in was.keys().filter(|k| !kept.contains(*k)) {
            loro(map.delete(key))?;
        }
        if let Some(names) = homes::names(t.name, &self.synced) {
            let homes = self.homes.entry(t.name).or_default();
            for (home, record) in new.iter().filter(|(home, record)| was.get(home.as_str()) != Some(&record.as_str())) {
                let name = homes::name_in(&homes.as_wanted(t.name, home, record));
                homes.set(home, name);
            }
            for home in was.keys().filter(|k| !kept.contains(*k)) {
                homes.set(home, None);
            }
            homes.settle(t.name);
            let behind = names.into_iter().filter(|(home, name)| homes.name(home).is_some_and(|n| n != name)).map(|(home, _)| home);
            self.behind.entry(t.name).or_default().extend(behind);
        }
        Ok(())
    }

    /// Writes how the objects of `space` in one drawing differ from those in the one before.
    /// `other` are the block names, in lower case, that mean another block now.
    fn write_objects(
        &mut self,
        space: &Space,
        (was, old): (&Drawing, &EntityStore),
        (now, new): (&Drawing, &EntityStore),
        other: &HashSet<String>,
    ) -> Result<(), Error> {
        let doc = self.link.doc();
        let (shapes, looks, places) = (doc.get_map(space.shape()), doc.get_map(space.look()), doc.get_map(space.order()));
        let (mut written, removed) = compare(old, new);
        if !other.is_empty() {
            let has: HashSet<Handle> = written.iter().map(|e| e.handle).collect();
            let names_other = |e: &Entity| homes::block_of(&e.kind).is_some_and(|b| other.contains(&b.to_ascii_lowercase()));
            written.extend(new.iter().filter(|e| !has.contains(&e.handle) && names_other(e)).cloned());
        }
        for e in &written {
            let key = hex(e.handle);
            let before = old.get(e.handle);
            let kind = homes::by_home(now, &e.kind);
            // One whose block was gone, while another had that name, has only now come to name that
            // other one: the document still names the one that is gone.
            let stale = |o: &Arc<Entity>| {
                let (from, to) = (homes::block_of(&o.kind), homes::block_of(&e.kind));
                let turned = from != to || to.is_some_and(|b| other.contains(&b.to_ascii_lowercase()));
                turned
                    && text(&shapes, &key)
                        .and_then(|s| serde_json::from_str::<EntityKind>(&s).ok())
                        .is_some_and(|there| homes::block_of(&there) != homes::block_of(&kind))
            };
            if before.is_none_or(|o| homes::by_home(was, &o.kind) != kind || stale(o)) {
                loro(shapes.insert(&key, json(&kind)?))?;
            }
            if before.is_none_or(|o| o.common != e.common) {
                loro(looks.insert(&key, json(&e.common)?))?;
            }
            if homes::block_of(&e.kind).is_some_and(|b| now.block(b).is_none() && self.homes.get(homes::BLOCKS).is_some_and(|h| h.find(b).is_some()))
            {
                self.unnamed.push((space.clone(), e.handle));
            }
        }
        for h in removed {
            // Its look and place stay: someone may be changing its shape right now, and then the
            // object is back with both.
            loro(shapes.delete(&hex(h)))?;
        }
        let known = self.objects.entry(space.clone()).or_default();
        let list: Vec<Handle> = new.iter().map(|e| e.handle).collect();
        for (i, place) in order::assign(&list, |h| known.get(h).map(String::as_str)) {
            if let Some(h) = list.get(i) {
                loro(places.insert(&hex(*h), place.as_str()))?;
                known.insert(*h, place);
            }
        }
        Ok(())
    }

    /// Takes what imports changed into `d` and every drawing of `history` (its undo and redo steps
    /// and what a running command would go back to). In all of them the objects and rows others
    /// wrote become as they wrote them, so taking a step back never takes back another person's
    /// work. Flush first: an entry this replica changed too is then already in the document.
    pub fn apply<'a>(&mut self, d: &'a mut Arc<Drawing>, history: impl IntoIterator<Item = &'a mut Arc<Drawing>>) -> Result<Applied, Error> {
        let changed = self.link.take_changed();
        if changed.is_empty() && self.shared.is_empty() && self.unnamed.is_empty() && self.behind.values().all(BTreeSet::is_empty) {
            return Ok(Applied::default());
        }
        if changed.contains_key(META) {
            check_schema(&self.link)?;
        }
        let patch = self.read(&changed);
        let mut applied = Applied::default();
        let same = Arc::ptr_eq(d, &self.synced);
        let mut synced = self.synced.clone();
        applied.changed = self.patch_synced(Arc::make_mut(&mut synced), &patch);
        self.synced = synced.clone();
        let placed = placed(&synced, &patch);
        let was = d.clone();
        if same {
            *d = synced.clone();
        } else {
            self.patch_step(Arc::make_mut(d), &patch, &placed);
        }
        homes::same_tabs(&was, d);
        // Steps can share one drawing, with each other and with `d`; keep them shared.
        let mut done: HashMap<*const Drawing, Arc<Drawing>> = HashMap::from([(Arc::as_ptr(&was), d.clone())]);
        let mut held = vec![was];
        for h in history {
            let at = Arc::as_ptr(h);
            if let Some(to) = done.get(&at) {
                *h = to.clone();
                continue;
            }
            // Keeps the address from being used again while `done` knows it.
            held.push(h.clone());
            self.patch_step(Arc::make_mut(h), &patch, &placed);
            homes::same_tabs(d, h);
            done.insert(at, h.clone());
        }
        applied.removed = patch.objects.iter().filter(|o| !o.again && o.entity.is_none()).map(|o| o.handle).collect();
        applied.written = patch.objects.iter().filter(|o| !o.again).map(|o| o.handle).collect();
        Ok(applied)
    }

    /// The document's drawing read afresh, to check a drawing kept in step against.
    pub fn materialize(&self) -> Result<Drawing, Error> {
        check_schema(&self.link)?;
        Ok(Replica::new(self.link.clone(), Arc::default()).read_all())
    }

    fn read_all(&mut self) -> Drawing {
        let mut d = Drawing::default();
        if let Some(start) = text(&self.link.doc().get_map(META), START_KEY) {
            tables::set_start(&mut d, &start);
        }
        for t in TABLES {
            let map = self.link.doc().get_map(table(t.name));
            let mut rows: Vec<(String, String, String)> = Vec::new();
            map.for_each(|k, v| {
                if let ValueOrContainer::Value(LoroValue::String(s)) = v
                    && let Some((place, record)) = split_row(&s)
                {
                    rows.push((place.into(), k.into(), record.into()));
                }
            });
            rows.sort();
            if matches!(t.name, homes::LAYOUTS | homes::BLOCKS) {
                let homes = self.homes.entry(t.name).or_default();
                for (_, home, record) in &rows {
                    homes.set(home, homes::name_in(record));
                }
                homes.settle(t.name);
                for (_, home, record) in &mut rows {
                    *record = shown(t.name, homes, home, std::mem::take(record));
                }
            }
            let places = rows.iter().map(|(p, k, _)| (k.clone(), p.clone())).collect();
            self.rows.insert(t.name, places);
            let rows: Rows = rows.into_iter().map(|(_, k, v)| (k, v)).collect();
            (t.set)(&mut d, &rows);
        }
        for space in Space::all(&d) {
            let objects = self.read_space(&space);
            if let Some(s) = store_mut(&mut d, &space) {
                let mut new = EntityStore::new();
                for e in objects {
                    new.push(e);
                }
                new.set_home(s.home().map(Into::into));
                *s = new;
            }
        }
        d.take_lane(self.first_handle());
        d
    }

    fn read_space(&mut self, space: &Space) -> Vec<Entity> {
        let doc = self.link.doc();
        let (shapes, looks, places) = (doc.get_map(space.shape()), doc.get_map(space.look()), doc.get_map(space.order()));
        let blocks = self.homes.get(homes::BLOCKS);
        let known = self.objects.entry(space.clone()).or_default();
        places.for_each(|k, v| {
            if let (Some(h), ValueOrContainer::Value(LoroValue::String(s))) = (unhex(k), v) {
                known.insert(h, s.to_string());
            }
        });
        let mut objects = Vec::new();
        shapes.for_each(|k, v| {
            if let ValueOrContainer::Value(LoroValue::String(s)) = v {
                objects.extend(entity(k, &s, text(&looks, k).as_deref(), blocks).map(|(e, _)| e));
            }
        });
        objects.sort_by_cached_key(|e| (known.get(&e.handle).cloned().unwrap_or_default(), e.handle));
        objects
    }

    /// The changed entries as they now read. Places are taken into [`Replica::objects`] and
    /// [`Replica::rows`] on the way.
    fn read(&mut self, changed: &Changed) -> Patch {
        let mut patch = Patch::default();
        let mut touched: HashMap<Space, BTreeSet<String>> = HashMap::new();
        let mut tables = std::mem::take(&mut self.behind);
        for (root, keys) in changed {
            match parse_root(root) {
                Some(Root::Objects(space)) => {
                    if *root == space.order() {
                        patch.moved.entry(space.clone()).or_default().extend(keys.iter().filter_map(|k| unhex(k)));
                    }
                    touched.entry(space).or_default().extend(keys.iter().cloned());
                }
                Some(Root::Table(name)) => {
                    let Some(t) = tables::table(&name) else { continue };
                    tables.entry(t.name).or_default().extend(keys.iter().cloned());
                }
                Some(Root::Meta) | None => {}
            }
        }
        for t in TABLES {
            let Some(keys) = tables.remove(t.name).filter(|keys| !keys.is_empty()) else { continue };
            let rows = self.read_rows(t, keys);
            // A layout or block set again after someone deleted it brings objects no event named.
            let space = |home: &String| match t.name {
                homes::LAYOUTS => Some(Space::Layout(home.clone())),
                homes::BLOCKS => Some(Space::Block(home.clone())),
                _ => None,
            };
            for space in rows.iter().filter(|(_, r)| r.is_some()).filter_map(|(home, _)| space(home)) {
                if store(&self.synced, &space).is_none() {
                    let map = self.link.doc().get_map(space.shape());
                    touched.entry(space).or_default().extend(map.keys().map(|k| k.to_string()));
                }
            }
            patch.rows.push((t, rows));
        }
        // Objects nobody wrote that can name another block now.
        let mut again: HashSet<(Space, Handle)> = std::mem::take(&mut self.unnamed).into_iter().collect();
        let blocks = patch.rows.iter().find(|(t, _)| t.name == homes::BLOCKS).map(|(_, rows)| rows.as_slice()).unwrap_or_default();
        if let (false, Some(was), Some(now)) = (blocks.is_empty(), homes::names(homes::BLOCKS, &self.synced), self.homes.get(homes::BLOCKS)) {
            let names = blocks.iter().map(|(home, _)| (home.as_str(), was.get(home).map(String::as_str), now.name(home)));
            again.extend(naming(&self.synced, names));
        }
        again.retain(|(space, handle)| touched.entry(space.clone()).or_default().insert(hex(*handle)));
        for space in std::mem::take(&mut self.shared) {
            let map = self.link.doc().get_map(space.shape());
            touched.entry(space).or_default().extend(map.keys().map(|k| k.to_string()));
        }
        for (space, keys) in touched {
            let doc = self.link.doc();
            let (shapes, looks, places) = (doc.get_map(space.shape()), doc.get_map(space.look()), doc.get_map(space.order()));
            let blocks = self.homes.get(homes::BLOCKS);
            let known = self.objects.entry(space.clone()).or_default();
            for key in keys {
                let Some(handle) = unhex(&key) else { continue };
                if let Some(place) = text(&places, &key) {
                    known.insert(handle, place);
                }
                let read = text(&shapes, &key).and_then(|s| entity(&key, &s, text(&looks, &key).as_deref(), blocks));
                let (entity, block) = read.map_or((None, None), |(e, block)| (Some(e), block));
                // One that comes back has its old place.
                if entity.is_some() && store(&self.synced, &space).is_none_or(|s| !s.contains(handle)) {
                    patch.moved.entry(space.clone()).or_default().insert(handle);
                }
                patch.objects.push(Object { space: space.clone(), handle, entity, block, again: again.contains(&(space.clone(), handle)) });
            }
        }
        patch
    }

    /// The rows `keys` of `t` as they now read, and those of layouts and blocks that show with
    /// another name because of them.
    fn read_rows(&mut self, t: &'static Table, mut keys: BTreeSet<String>) -> Vec<(String, Option<String>)> {
        let map = self.link.doc().get_map(table(t.name));
        let places = self.rows.entry(t.name).or_default();
        let mut read = |key: &String| {
            let row = text(&map, key);
            let (place, record) = split_row(row.as_deref()?)?;
            places.insert(key.clone(), place.into());
            Some(record.to_string())
        };
        let mut rows: Vec<_> = keys.iter().map(|key| (key.clone(), read(key))).collect();
        if matches!(t.name, homes::LAYOUTS | homes::BLOCKS) {
            let homes = self.homes.entry(t.name).or_default();
            for (home, record) in &rows {
                homes.set(home, record.as_deref().and_then(homes::name_in));
            }
            for home in homes.settle(t.name) {
                if keys.insert(home.clone()) {
                    let record = read(&home);
                    rows.push((home, record));
                }
            }
            for (home, record) in &mut rows {
                *record = record.take().map(|r| shown(t.name, homes, home, r));
            }
        }
        rows
    }

    /// Makes `d`, the drawing as the document had it, the drawing as the document has it now.
    /// Returns whether that changed any.
    fn patch_synced(&self, d: &mut Drawing, patch: &Patch) -> bool {
        let mut any = false;
        // Layouts and blocks first (`TABLES` ends with them): objects go into them.
        for (t, changed) in &patch.rows {
            any |= self.patch_rows(d, t, changed);
        }
        let mut raised: HashMap<&Space, Vec<Entity>> = HashMap::new();
        for o in &patch.objects {
            let Some(s) = store_mut(d, &o.space) else { continue };
            any |= match &o.entity {
                Some(e) if s.contains(o.handle) && !patch.is_moved(o) => s.get(o.handle).is_some_and(|x| x.as_ref() != e) && s.replace(e.clone()),
                Some(e) => {
                    s.remove(o.handle);
                    raised.entry(&o.space).or_default().push(e.clone());
                    true
                }
                None => s.remove(o.handle).is_some(),
            };
        }
        for (space, mut objects) in raised {
            let (Some(s), Some(places)) = (store_mut(d, space), self.objects.get(space)) else { continue };
            let at = |e: &Entity| (places.get(&e.handle).map(String::as_str).unwrap_or_default(), e.handle);
            objects.sort_by(|a, b| at(a).cmp(&at(b)));
            // Most of what comes in is new, and goes on top.
            let on_top = s.last().is_none_or(|top| objects.first().is_none_or(|e| at(top) < at(e)));
            objects.into_iter().for_each(|e| s.push(e));
            if !on_top {
                s.sort_by_key(at);
            }
        }
        any
    }

    fn patch_rows(&self, d: &mut Drawing, t: &Table, changed: &[(String, Option<String>)]) -> bool {
        let mut rows = (t.rows)(d);
        let before = rows.clone();
        let mut at: HashMap<String, usize> = rows.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect();
        let mut dropped = HashSet::new();
        for (key, record) in changed {
            match (at.get(key), record) {
                (Some(i), Some(r)) => {
                    if let Some(row) = rows.get_mut(*i) {
                        row.1.clone_from(r);
                    }
                }
                (Some(_), None) => {
                    dropped.insert(key);
                }
                (None, Some(r)) => {
                    at.insert(key.clone(), rows.len());
                    rows.push((key.clone(), r.clone()));
                }
                (None, None) => {}
            }
        }
        rows.retain(|(k, _)| !dropped.contains(k));
        let places = self.rows.get(t.name);
        let mut at = standing(rows.iter().map(|(k, _)| (places.and_then(|p| p.get(k)), k.clone()))).into_iter();
        rows.sort_by_cached_key(|_| at.next());
        if rows == before {
            return false;
        }
        if let Some(names) = homes::names(t.name, d) {
            self.tell_apart(t, &mut rows, changed, &names);
        }
        let old = d.blocks.clone();
        (t.set)(d, &rows);
        if t.name == homes::BLOCKS {
            homes::follow_blocks(&old, d);
        }
        true
    }

    /// Gives those of `rows` that have the name of one of `changed` another: a step back can have a
    /// layout or block under the name it had then, which is someone else's now. It keeps the name
    /// it has now, then. `names` are the names of the drawing by home.
    fn tell_apart(&self, t: &Table, rows: &mut Rows, changed: &[(String, Option<String>)], names: &HashMap<String, String>) {
        let changed: HashSet<&str> = changed.iter().filter(|(_, r)| r.is_some()).map(|(home, _)| home.as_str()).collect();
        let mut taken = Taken::new(t.name);
        for (_, record) in rows.iter().filter(|(home, _)| changed.contains(home.as_str())) {
            homes::name_in(record).map(|name| taken.take(&name));
        }
        let mut late = Vec::new();
        for (i, (home, _)) in rows.iter().enumerate().filter(|(_, (home, _))| !changed.contains(home.as_str())) {
            if let Some(name) = names.get(home).filter(|name| !taken.take(name)) {
                late.push((i, name));
            }
        }
        let homes = self.homes.get(t.name);
        for (i, name) in late {
            let Some((home, record)) = rows.get_mut(i) else { continue };
            let now = homes.and_then(|h| h.name(home)).filter(|now| taken.take(now)).map(str::to_string);
            let to = now.unwrap_or_else(|| taken.take_numbered(name));
            if let Some(row) = tables::renamed(t.name, record, &to) {
                *record = row;
            }
        }
    }

    /// Takes `patch` into an earlier drawing, or one a command is changing. [`Replica::synced`]
    /// has it already.
    fn patch_step(&self, d: &mut Drawing, patch: &Patch, placed: &[Placed<'_>]) {
        let mut rows: Vec<(&'static Table, Vec<(String, Option<String>)>)> = patch.rows.clone();
        // A layout or block this step lacks, because this person made it later, comes into it once
        // someone else draws there: going back must not take that away.
        let mut wanted: HashSet<Space> = patch.objects.iter().filter(|o| !o.again && o.entity.is_some()).map(|o| o.space.clone()).collect();
        // So does a block they name, when this step has another block of that name.
        for (home, e) in patch.objects.iter().filter(|o| !o.again).filter_map(|o| Some((o.block.as_ref()?, o.entity.as_ref()?))) {
            if homes::block_of(&e.kind).is_some_and(|name| d.block(name).is_some()) {
                wanted.insert(Space::Block(home.clone()));
            }
        }
        wanted.retain(|space| store(d, space).is_none() && store(&self.synced, space).is_some());
        for (name, home) in wanted.iter().filter_map(listed) {
            let Some(t) = tables::table(name) else { continue };
            let Some((_, record)) = (t.rows)(&self.synced).into_iter().find(|(k, _)| k == home) else { continue };
            match rows.iter_mut().find(|(r, _)| r.name == name) {
                Some((_, rows)) if rows.iter().any(|(k, _)| k == home) => {}
                Some((_, rows)) => rows.push((home.into(), Some(record))),
                None => rows.push((t, vec![(home.into(), Some(record))])),
            }
        }
        let mut came = Vec::new();
        for (t, changed) in &rows {
            let had: HashSet<Space> = Space::all(d).into_iter().collect();
            self.patch_rows(d, t, changed);
            for space in Space::all(d).into_iter().filter(|s| !had.contains(s)) {
                if let (Some(all), Some(s)) = (store(&self.synced, &space), store_mut(d, &space)) {
                    let home = s.home().map(Into::into);
                    *s = all.clone();
                    s.set_home(home);
                    came.push(space);
                }
            }
        }
        // What came names its blocks as the document's drawing does.
        for space in came {
            let Some(s) = store(d, &space) else { continue };
            let name = |e: &Arc<Entity>| {
                let block = homes::block_of(&e.kind)?;
                let (key, b) = self.synced.blocks.get_key_value(block)?;
                let to = block_key(d, homes::of_block(key, b)).filter(|to| *to != key)?;
                Some((e.handle, to.clone()))
            };
            let names: Vec<(Handle, String)> = s.iter().filter_map(name).collect();
            for (h, name) in names {
                store_mut(d, &space).map(|s| s.modify(h, |e| homes::set_block(&mut e.kind, &name)));
            }
        }
        let mut fit = Fit::default();
        for o in patch.objects.iter().filter(|o| !o.again) {
            let entity = o.entity.as_ref().map(|e| fit.entity(d, e, o.block.as_deref()));
            let holds = store(d, &o.space).map(|s| s.get(o.handle).map(|x| entity.as_deref() == Some(x.as_ref())));
            match (holds, entity) {
                (Some(Some(false)), Some(e)) => {
                    store_mut(d, &o.space).map(|s| s.replace(e.into_owned()));
                }
                (Some(Some(_)), None) => {
                    store_mut(d, &o.space).map(|s| s.remove(o.handle));
                }
                _ => {}
            }
        }
        for p in placed {
            let entity = fit.entity(d, p.entity, p.block);
            let Some(s) = store_mut(d, p.space) else { continue };
            let h = entity.handle;
            if !s.contains(h) {
                s.push(entity.into_owned());
            } else if !p.moved {
                continue;
            }
            let under = p.under.iter().find(|a| s.contains(**a));
            let above = p.above.iter().find(|a| s.contains(**a));
            match (under, above) {
                (Some(under), _) => {
                    if s.neighbours(h).is_none_or(|(b, _)| b != Some(*under)) {
                        s.move_next_to(h, *under, true);
                    }
                }
                (None, Some(above)) => {
                    s.move_next_to(h, *above, false);
                }
                // The step has none of the objects around it.
                (None, None) if p.under.is_empty() => {
                    s.send_to_back(h);
                }
                (None, None) => {}
            }
        }
    }
}

#[derive(Default)]
struct Patch {
    rows: Vec<(&'static Table, Vec<(String, Option<String>)>)>,
    objects: Vec<Object>,
    /// Objects whose place in the draw order was written.
    moved: HashMap<Space, HashSet<Handle>>,
}

impl Patch {
    fn is_moved(&self, o: &Object) -> bool {
        self.moved.get(&o.space).is_some_and(|m| m.contains(&o.handle))
    }
}

struct Object {
    space: Space,
    handle: Handle,
    entity: Option<Entity>,
    /// The home of the block it names.
    block: Option<String>,
    /// Nobody wrote it: only the block it names can read otherwise. Earlier drawings see to that
    /// themselves ([`homes::follow_blocks`]).
    again: bool,
}

/// Fits objects of the document's drawing into another one, where the block they name can have
/// another name.
#[derive(Default)]
struct Fit<'a> {
    /// The names of blocks there, by home.
    keys: HashMap<&'a str, Option<String>>,
}

impl<'a> Fit<'a> {
    fn entity(&mut self, d: &Drawing, e: &'a Entity, block: Option<&'a str>) -> Cow<'a, Entity> {
        let key = block.and_then(|home| self.keys.entry(home).or_insert_with(|| block_key(d, home).cloned()).as_ref());
        match (key, homes::block_of(&e.kind)) {
            (Some(key), Some(name)) if !key.eq_ignore_ascii_case(name) => {
                let mut e = e.clone();
                homes::set_block(&mut e.kind, key);
                Cow::Owned(e)
            }
            _ => Cow::Borrowed(e),
        }
    }
}

/// An object someone wrote, and the nearest objects under and above it.
struct Placed<'a> {
    space: &'a Space,
    entity: &'a Entity,
    block: Option<&'a str>,
    /// New, or put elsewhere in the draw order.
    moved: bool,
    under: Vec<Handle>,
    above: Vec<Handle>,
}

/// How many objects on each side of one are tried as the one to put it next to.
const AROUND: usize = 16;

/// The objects `patch` sets, in draw order, with their places in `d`.
fn placed<'a>(d: &Drawing, patch: &'a Patch) -> Vec<Placed<'a>> {
    let mut out: Vec<Placed<'a>> = Vec::new();
    let mut spaces: HashMap<&Space, HashMap<Handle, (&'a Entity, &'a Object)>> = HashMap::new();
    for o in patch.objects.iter().filter(|o| !o.again) {
        if let Some(e) = &o.entity {
            spaces.entry(&o.space).or_default().insert(o.handle, (e, o));
        }
    }
    for (space, mut objects) in spaces {
        let Some(s) = store(d, space) else { continue };
        let mut at = out.len();
        let mut last: Vec<Handle> = Vec::new();
        for e in s.iter() {
            // Those still waiting for the objects above them.
            for p in out.iter_mut().skip(at) {
                p.above.push(e.handle);
            }
            while out.get(at).is_some_and(|p| p.above.len() >= AROUND) {
                at += 1;
            }
            if let Some((entity, o)) = objects.remove(&e.handle) {
                let (block, moved) = (o.block.as_deref(), patch.is_moved(o));
                out.push(Placed { space, entity, block, moved, under: last.iter().rev().copied().collect(), above: Vec::new() });
            } else if objects.is_empty() && at == out.len() {
                break;
            }
            if last.len() == AROUND {
                last.remove(0);
            }
            last.push(e.handle);
        }
    }
    out
}

/// The objects of `d` whose entry can name another block than they do, as blocks came, went or got
/// another name: `blocks` are homes with the name each had and the one it has.
fn naming<'a>(d: &Drawing, blocks: impl Iterator<Item = (&'a str, Option<&'a str>, Option<&'a str>)>) -> Vec<(Space, Handle)> {
    let mut names = HashSet::new();
    for (home, was, now) in blocks {
        if was != now && [was, now].into_iter().flatten().any(|name| name != home) {
            names.extend([Some(home), was, now].into_iter().flatten().map(str::to_ascii_lowercase));
        }
    }
    let mut out = Vec::new();
    if names.is_empty() {
        return out;
    }
    for space in Space::all(d) {
        let Some(s) = store(d, &space) else { continue };
        let named = s.iter().filter(|e| homes::block_of(&e.kind).is_some_and(|b| names.contains(&b.to_ascii_lowercase())));
        out.extend(named.map(|e| (space.clone(), e.handle)));
    }
    out
}

/// `record`, the row of a layout or block, with the name it shows with.
fn shown(table: &str, homes: &Homes, home: &str, record: String) -> String {
    homes.instead(home).and_then(|name| tables::renamed(table, &record, name)).unwrap_or(record)
}

/// An object from its entries, and the home of the block it names. One whose shape does not read
/// is passed over, and one whose look does not gets the default properties.
fn entity(key: &str, shape: &str, look: Option<&str>, blocks: Option<&Homes>) -> Option<(Entity, Option<String>)> {
    let handle = unhex(key)?;
    let mut kind: EntityKind = serde_json::from_str(shape).map_err(|e| log::warn!("co-editing passes over object {key}: {e}")).ok()?;
    let common: Common = look.and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
    let block = blocks.and_then(|b| b.show_block(&mut kind));
    Some((Entity { handle, common, kind }, block))
}

fn check_schema(link: &Link) -> Result<(), Error> {
    match link.doc().get_map(META).get(SCHEMA_KEY) {
        Some(ValueOrContainer::Value(LoroValue::I64(n))) if n == i64::from(SCHEMA) => Ok(()),
        Some(ValueOrContainer::Value(LoroValue::I64(n))) => Err(Error::Schema(n)),
        _ => Err(Error::Schema(0)),
    }
}

/// Where two drawings first differ in what a room holds; `None` when they hold the same.
pub fn difference(a: &Drawing, b: &Drawing) -> Option<String> {
    for t in TABLES {
        let (x, y) = ((t.rows)(a), (t.rows)(b));
        if let Some((p, q)) = x.iter().zip(&y).find(|(p, q)| p != q) {
            return Some(format!("{}: {p:?} and {q:?}", t.name));
        }
        if x.len() != y.len() {
            return Some(format!("{}: {} rows and {}", t.name, x.len(), y.len()));
        }
    }
    for space in Space::all(a) {
        let (Some(x), Some(y)) = (store(a, &space), store(b, &space)) else {
            return Some(format!("{space:?} is in one only"));
        };
        if let Some((p, q)) = x.iter().zip(y.iter()).find(|(p, q)| p != q) {
            return Some(format!("{space:?}: {p:?} and {q:?}"));
        }
        if x.len() != y.len() {
            return Some(format!("{space:?}: {} objects and {}", x.len(), y.len()));
        }
    }
    None
}

/// What a room does not hold of `d`: file data kept only to be written back, and pictures' pixels.
pub fn left_out(d: &Drawing) -> Vec<String> {
    let mut out = Vec::new();
    if *d.foreign != cadcraft_doc::foreign::Foreign::default() {
        out.push("parts of the file CADCraft keeps only to save them again (custom objects, dictionaries)".into());
    }
    if d.file_page_setups.is_some() {
        out.push("the file's own records of its named page setups".into());
    }
    let images = d
        .model
        .iter()
        .chain(d.layouts.iter().flat_map(|l| l.entities.iter()))
        .filter(|e| matches!(e.kind, cadcraft_doc::EntityKind::Image(_)))
        .count();
    if images > 0 {
        out.push(format!("the pixels of {images} attached picture(s): others see their frames"));
    }
    if d.blocks.values().any(|b| b.xref_path.is_some()) {
        out.push("external references: others see them as they were last loaded here".into());
    }
    out
}
