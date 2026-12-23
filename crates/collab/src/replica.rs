//! A drawing's replica: the Loro document and the "synced" drawing, the drawing as it was when the
//! document last matched it.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use cadcraft_doc::{Common, Drawing, Entity, EntityKind, EntityStore, Handle};
use loro::{LoroMap, LoroValue, ValueOrContainer};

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
}

type Places<K> = HashMap<K, String>;

pub struct Replica {
    link: Link,
    synced: Arc<Drawing>,
    objects: HashMap<Space, Places<Handle>>,
    rows: HashMap<&'static str, Places<String>>,
}

impl std::fmt::Debug for Replica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Replica").field("link", &self.link).finish_non_exhaustive()
    }
}

fn store<'a>(d: &'a Drawing, space: &Space) -> Option<&'a EntityStore> {
    match space {
        Space::Model => Some(&d.model),
        Space::Layout(n) => d.layouts.iter().find(|l| l.name == *n).map(|l| &l.entities),
        Space::Block(n) => d.blocks.get(n.as_str()).map(|b| &b.entities),
    }
}

fn store_mut<'a>(d: &'a mut Drawing, space: &Space) -> Option<&'a mut EntityStore> {
    match space {
        Space::Model => Some(&mut d.model),
        Space::Layout(n) => d.layouts.iter_mut().find(|l| l.name == *n).map(|l| &mut l.entities),
        Space::Block(n) => d.blocks.get_mut(n.as_str()).map(|b| &mut Arc::make_mut(b).entities),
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
        Replica { link, synced, objects: HashMap::new(), rows: HashMap::new() }
    }

    /// Writes `d` into an empty room. The drawing must take its new handles from
    /// [`Replica::first_handle`] on.
    pub fn seed(link: Link, d: &Arc<Drawing>) -> Result<Replica, Error> {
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

    /// Writes what `d` changed since the last flush or apply. Returns whether anything did.
    pub fn flush(&mut self, d: &Arc<Drawing>) -> Result<bool, Error> {
        if Arc::ptr_eq(d, &self.synced) {
            return Ok(false);
        }
        let before = self.link.doc().oplog_vv();
        self.write(d)?;
        self.link.doc().commit();
        Ok(before != self.link.doc().oplog_vv())
    }

    fn write(&mut self, d: &Arc<Drawing>) -> Result<(), Error> {
        let old = std::mem::replace(&mut self.synced, d.clone());
        for t in TABLES {
            if !(t.same)(&old, d) {
                self.write_table(t, &(t.rows)(&old), &(t.rows)(d))?;
            }
        }
        for space in Space::all(d) {
            let Some(new) = store(d, &space) else { continue };
            let none = EntityStore::default();
            let old = match store(&old, &space) {
                Some(old) => old,
                None => {
                    self.clear_leftovers(&space, new)?;
                    &none
                }
            };
            if new.content_token() != old.content_token() {
                self.write_objects(&space, old, new)?;
            }
        }
        // The objects of a layout or block that is gone go with it.
        for space in Space::all(&old) {
            if store(d, &space).is_none()
                && let Some(gone) = store(&old, &space)
            {
                self.write_objects(&space, gone, &EntityStore::default())?;
            }
        }
        Ok(())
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
            loro(map.insert(key, format!("{place} {record}")))?;
        }
        let kept: HashSet<&str> = keys.into_iter().collect();
        for key in was.keys().filter(|k| !kept.contains(*k)) {
            loro(map.delete(key))?;
        }
        Ok(())
    }

    fn write_objects(&mut self, space: &Space, old: &EntityStore, new: &EntityStore) -> Result<(), Error> {
        let doc = self.link.doc();
        let (shapes, looks, places) = (doc.get_map(space.shape()), doc.get_map(space.look()), doc.get_map(space.order()));
        let (written, removed) = compare(old, new);
        for e in &written {
            let key = hex(e.handle);
            let was = old.get(e.handle);
            if was.is_none_or(|o| o.kind != e.kind) {
                loro(shapes.insert(&key, json(&e.kind)?))?;
            }
            if was.is_none_or(|o| o.common != e.common) {
                loro(looks.insert(&key, json(&e.common)?))?;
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
        if changed.is_empty() {
            return Ok(Applied::default());
        }
        if changed.contains_key(META) {
            check_schema(&self.link)?;
        }
        let patch = self.read(&changed);
        let mut applied = Applied { changed: false, removed: Vec::new() };
        let same = Arc::ptr_eq(d, &self.synced);
        let mut synced = self.synced.clone();
        applied.changed = self.patch(Arc::make_mut(&mut synced), &patch);
        if same {
            *d = synced.clone();
        } else {
            self.patch(Arc::make_mut(d), &patch);
        }
        self.synced = synced;
        // Steps can share one drawing; keep them shared.
        let mut done: HashMap<*const Drawing, Arc<Drawing>> = HashMap::new();
        let mut held = Vec::new();
        for h in history {
            let at = Arc::as_ptr(h);
            if let Some(to) = done.get(&at) {
                *h = to.clone();
                continue;
            }
            // Keeps the address from being used again while `done` knows it.
            held.push(h.clone());
            self.patch(Arc::make_mut(h), &patch);
            done.insert(at, h.clone());
        }
        applied.removed = patch.objects.iter().filter(|o| o.entity.is_none()).map(|o| o.handle).collect();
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
                *s = new;
            }
        }
        d.handseed = self.first_handle();
        d
    }

    fn read_space(&mut self, space: &Space) -> Vec<Entity> {
        let doc = self.link.doc();
        let (shapes, looks, places) = (doc.get_map(space.shape()), doc.get_map(space.look()), doc.get_map(space.order()));
        let known = self.objects.entry(space.clone()).or_default();
        places.for_each(|k, v| {
            if let (Some(h), ValueOrContainer::Value(LoroValue::String(s))) = (unhex(k), v) {
                known.insert(h, s.to_string());
            }
        });
        let mut objects = Vec::new();
        shapes.for_each(|k, v| {
            if let ValueOrContainer::Value(LoroValue::String(s)) = v {
                objects.extend(entity(k, &s, text(&looks, k).as_deref()));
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
        for (root, keys) in changed {
            match parse_root(root) {
                Some(Root::Objects(space)) => {
                    if *root == space.order() {
                        patch.moved.insert(space.clone());
                    }
                    touched.entry(space).or_default().extend(keys.iter().cloned());
                }
                Some(Root::Table(name)) => {
                    let Some(t) = tables::table(&name) else { continue };
                    let map = self.link.doc().get_map(root.as_str());
                    let places = self.rows.entry(t.name).or_default();
                    let mut rows = Vec::new();
                    for key in keys {
                        let row = text(&map, key);
                        let row = row.as_deref().and_then(split_row);
                        if let Some((place, _)) = row {
                            places.insert(key.clone(), place.into());
                        }
                        rows.push((key.clone(), row.map(|(_, record)| record.to_string())));
                    }
                    patch.rows.push((t, rows));
                }
                Some(Root::Meta) | None => {}
            }
        }
        // A layout or block set again after someone deleted it brings objects no event named.
        for (t, rows) in &patch.rows {
            let space: fn(String) -> Space = match t.name {
                "layouts" => Space::Layout,
                "blocks" => Space::Block,
                _ => continue,
            };
            for (_, record) in rows {
                let name = record.as_deref().and_then(|r| serde_json::from_str::<serde_json::Value>(r).ok());
                let Some(name) = name.as_ref().and_then(|v| v.get("name")).and_then(|n| n.as_str()) else { continue };
                let space = space(name.to_string());
                if store(&self.synced, &space).is_none() {
                    let map = self.link.doc().get_map(space.shape());
                    touched.entry(space).or_default().extend(map.keys().map(|k| k.to_string()));
                }
            }
        }
        for (space, keys) in touched {
            let doc = self.link.doc();
            let (shapes, looks, places) = (doc.get_map(space.shape()), doc.get_map(space.look()), doc.get_map(space.order()));
            let known = self.objects.entry(space.clone()).or_default();
            for key in keys {
                let Some(handle) = unhex(&key) else { continue };
                if let Some(place) = text(&places, &key) {
                    known.insert(handle, place);
                }
                let entity = text(&shapes, &key).and_then(|s| entity(&key, &s, text(&looks, &key).as_deref()));
                patch.objects.push(Object { space: space.clone(), handle, entity });
            }
        }
        patch
    }

    /// Makes `d`'s objects and rows as `patch` has them. Returns whether that changed any.
    fn patch(&self, d: &mut Drawing, patch: &Patch) -> bool {
        let mut any = false;
        // Layouts and blocks first (`TABLES` ends with them): objects go into them.
        for (t, changed) in &patch.rows {
            let mut rows = (t.rows)(d);
            let before = rows.clone();
            for (key, record) in changed {
                match (rows.iter().position(|(k, _)| k == key), record) {
                    (Some(i), Some(r)) => {
                        if let Some(row) = rows.get_mut(i) {
                            row.1.clone_from(r);
                        }
                    }
                    (Some(i), None) => {
                        rows.remove(i);
                    }
                    (None, Some(r)) => rows.push((key.clone(), r.clone())),
                    (None, None) => {}
                }
            }
            let places = self.rows.get(t.name);
            let mut at = standing(rows.iter().map(|(k, _)| (places.and_then(|p| p.get(k)), k.clone()))).into_iter();
            rows.sort_by_cached_key(|_| at.next());
            if rows != before {
                (t.set)(d, &rows);
                any = true;
            }
        }
        let mut unsorted: HashSet<&Space> = patch.moved.iter().collect();
        for o in &patch.objects {
            let Some(s) = store_mut(d, &o.space) else { continue };
            any |= match &o.entity {
                Some(e) if s.contains(o.handle) => s.get(o.handle).is_some_and(|x| x.as_ref() != e) && s.replace(e.clone()),
                Some(e) => {
                    s.push(e.clone());
                    unsorted.insert(&o.space);
                    true
                }
                None => s.remove(o.handle).is_some(),
            };
        }
        for space in unsorted {
            let (Some(s), Some(places)) = (store_mut(d, space), self.objects.get(space)) else { continue };
            let at = standing(s.iter().map(|e| (places.get(&e.handle), e.handle)));
            if !at.is_sorted() {
                let at: HashMap<Handle, _> = s.iter().map(|e| e.handle).zip(at).collect();
                s.sort_by_key(|e| at.get(&e.handle).cloned());
                any = true;
            }
        }
        any
    }
}

#[derive(Default)]
struct Patch {
    rows: Vec<(&'static Table, Vec<(String, Option<String>)>)>,
    objects: Vec<Object>,
    moved: HashSet<Space>,
}

struct Object {
    space: Space,
    handle: Handle,
    entity: Option<Entity>,
}

/// An object from its entries. One whose shape does not read is passed over, and one whose look
/// does not gets the default properties.
fn entity(key: &str, shape: &str, look: Option<&str>) -> Option<Entity> {
    let handle = unhex(key)?;
    let kind: EntityKind = serde_json::from_str(shape).map_err(|e| log::warn!("co-editing passes over object {key}: {e}")).ok()?;
    let common: Common = look.and_then(|l| serde_json::from_str(l).ok()).unwrap_or_default();
    Some(Entity { handle, common, kind })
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
