//! Where a layout's or block's row and objects are kept in the document: its home.
//!
//! The home is the name the layout or block had when it was first written, and it stays when it is
//! renamed. So a rename moves no object: whoever draws in it under the old name at that moment, or
//! goes back to a step that has the old name, still means the same objects. The drawing carries it
//! in the object store ([`EntityStore::home`]) when it differs from the name.
//!
//! Two layouts or blocks can come to want one name: two people name them so at once. Both stay,
//! and one of them shows with a number after its name ([`Homes`]).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use cadcraft_doc::{Block, Drawing, Entity, EntityKind, EntityStore, Layout, NamedMap};
use serde::Deserialize;

use crate::tables::renamed;

pub(crate) const LAYOUTS: &str = "layouts";
pub(crate) const BLOCKS: &str = "blocks";

/// The home a layout has when nothing says otherwise. Names are case-insensitive.
pub(crate) fn by_layout_name(name: &str) -> String {
    name.to_lowercase()
}

pub(crate) fn of_layout(l: &Layout) -> Cow<'_, str> {
    l.entities.home().map_or_else(|| by_layout_name(&l.name).into(), Cow::Borrowed)
}

pub(crate) fn of_block<'a>(key: &'a str, b: &'a Block) -> &'a str {
    b.entities.home().unwrap_or(key)
}

/// The block `kind` names: that of an insert, of a multileader's content or of a dimension's picture.
pub(crate) fn block_of(kind: &EntityKind) -> Option<&str> {
    match kind {
        EntityKind::Insert(i) => Some(&i.block),
        EntityKind::MLeader(m) => m.block.as_ref().map(|b| b.block.as_str()),
        EntityKind::Dimension(d) => d.block.as_deref(),
        _ => None,
    }
}

/// Makes `kind` name the block `name`.
pub(crate) fn set_block(kind: &mut EntityKind, name: &str) {
    let block: Option<&mut String> = match kind {
        EntityKind::Insert(i) => Some(&mut i.block),
        EntityKind::MLeader(m) => m.block.as_mut().map(|i| &mut i.block),
        EntityKind::Dimension(d) => d.block.as_mut(),
        _ => None,
    };
    if let Some(block) = block {
        *block = name.into();
    }
}

/// `kind` as the document holds it, with the home of the block it names in `d`.
pub(crate) fn by_home<'a>(d: &Drawing, kind: &'a EntityKind) -> Cow<'a, EntityKind> {
    match block_of(kind).and_then(|name| d.block(name)).and_then(|b| b.entities.home()) {
        Some(home) => {
            let mut kind = kind.clone();
            set_block(&mut kind, home);
            Cow::Owned(kind)
        }
        None => Cow::Borrowed(kind),
    }
}

/// The names of the layouts or blocks of `d` by home, for the tables of those.
pub(crate) fn names(table: &str, d: &Drawing) -> Option<HashMap<String, String>> {
    match table {
        LAYOUTS => Some(d.layouts.iter().map(|l| (of_layout(l).into_owned(), l.name.clone())).collect()),
        BLOCKS => Some(d.blocks.iter().map(|(k, b)| (of_block(k, b).into(), k.clone())).collect()),
        _ => None,
    }
}

#[derive(Deserialize)]
struct Named {
    name: String,
    #[serde(default)]
    key: Option<String>,
}

/// The name a row of layouts or blocks gives. `None` for one that does not read.
pub(crate) fn name_in(record: &str) -> Option<String> {
    let row: Named = serde_json::from_str(record).ok()?;
    Some(row.key.unwrap_or(row.name))
}

/// What tells names of `table` apart: those of layouts are case-insensitive.
fn folded(table: &str, name: &str) -> String {
    if table == LAYOUTS { by_layout_name(name) } else { name.into() }
}

/// Names of one table that are taken, to give each layout or block one of its own.
pub(crate) struct Taken {
    table: &'static str,
    names: HashSet<String>,
    /// The number to try next after a name.
    next: HashMap<String, usize>,
}

impl Taken {
    pub fn new(table: &'static str) -> Taken {
        Taken { table, names: HashSet::new(), next: HashMap::new() }
    }

    /// Takes `name`. Returns whether it was free.
    pub fn take(&mut self, name: &str) -> bool {
        self.names.insert(folded(self.table, name))
    }

    /// Takes `name` with the first number after it that is free.
    pub fn take_numbered(&mut self, name: &str) -> String {
        let of = folded(self.table, name);
        let mut n = self.next.get(&of).copied().unwrap_or(2);
        loop {
            let numbered = format!("{name} ({n})");
            n += 1;
            if self.take(&numbered) {
                self.next.insert(of, n);
                return numbered;
            }
        }
    }
}

/// The names of the document's layouts or blocks.
#[derive(Default)]
pub(crate) struct Homes {
    /// Home → the name its row gives.
    wanted: BTreeMap<String, String>,
    /// Home → the name it shows with instead, as another one has the name it wants.
    instead: HashMap<String, String>,
    /// Homes by their name in lower case.
    lower: HashMap<String, String>,
}

impl Homes {
    pub fn set(&mut self, home: &str, name: Option<String>) {
        match name {
            Some(name) => self.wanted.insert(home.into(), name),
            None => self.wanted.remove(home),
        };
    }

    /// Settles who has which name after rows were [`Homes::set`]. Everyone comes to the same.
    /// Returns the homes that show with another name than before though their row may be as it was.
    pub fn settle(&mut self, table: &'static str) -> HashSet<String> {
        let mut taken = Taken::new(table);
        // First who has never had another name.
        let (own, renamed): (Vec<_>, Vec<_>) = self.wanted.iter().partition(|(home, name)| **home == folded(table, name));
        let late: Vec<_> = own.into_iter().chain(renamed).filter(|(_, name)| !taken.take(name)).collect();
        let instead: HashMap<String, String> = late.into_iter().map(|(home, name)| (home.clone(), taken.take_numbered(name))).collect();
        let was = std::mem::replace(&mut self.instead, instead);
        self.lower.clear();
        for home in self.wanted.keys() {
            self.lower.entry(home.to_ascii_lowercase()).or_insert_with(|| home.clone());
        }
        let differ = |home: &&String| was.get(*home) != self.instead.get(*home);
        was.keys().chain(self.instead.keys()).filter(differ).cloned().collect()
    }

    /// The name the layout or block shows with.
    pub fn name(&self, home: &str) -> Option<&str> {
        self.instead.get(home).or_else(|| self.wanted.get(home)).map(String::as_str)
    }

    /// The home `block` names in the document, without case when none has just that one.
    pub fn find(&self, block: &str) -> Option<&str> {
        self.wanted.get_key_value(block).map(|(home, _)| home).or_else(|| self.lower.get(&block.to_ascii_lowercase())).map(String::as_str)
    }

    /// The name the layout or block shows with, when it is not the one its row gives.
    pub fn instead(&self, home: &str) -> Option<&str> {
        self.instead.get(home).map(String::as_str)
    }

    /// `record`, a row of the drawing, as the document has it: with the name the layout or block
    /// wants, when it shows with another only as that one is taken.
    pub fn as_wanted<'a>(&self, table: &str, home: &str, record: &'a str) -> Cow<'a, str> {
        let wanted = self.instead.get(home).and_then(|instead| Some((instead, self.wanted.get(home)?)));
        match wanted.filter(|(instead, _)| name_in(record).as_ref() == Some(*instead)) {
            Some((_, wanted)) => renamed(table, record, wanted).map_or(Cow::Borrowed(record), Cow::Owned),
            None => Cow::Borrowed(record),
        }
    }

    /// Makes `kind`, as the document holds it, name its block as that one shows. Returns the
    /// block's home.
    pub fn show_block(&self, kind: &mut EntityKind) -> Option<String> {
        let block = block_of(kind)?;
        let home = self.find(block)?.to_string();
        if let Some(name) = self.name(&home).filter(|name| !name.eq_ignore_ascii_case(block)) {
            set_block(kind, name);
        }
        Some(home)
    }
}

/// Gives what names a block the name that block has in `d`. `old` are the blocks as they were
/// before some of them came, went or got other names. What names one that is not there names it by
/// its home, as in the document.
pub(crate) fn follow_blocks(old: &NamedMap<Arc<Block>>, d: &mut Drawing) {
    let now: HashMap<&str, &str> = d.blocks.iter().map(|(k, b)| (of_block(k, b), k.as_str())).collect();
    let mut moved: HashMap<*const Block, String> = HashMap::new();
    let mut had: HashSet<&str> = HashSet::new();
    for (k, b) in old.iter() {
        let home = of_block(k, b);
        had.insert(home);
        let to = now.get(home).copied().unwrap_or(home);
        if to != k {
            moved.insert(Arc::as_ptr(b), to.to_string());
        }
    }
    let new = now.iter().filter(|(home, k)| home != k && !had.contains(*home));
    let came: HashMap<String, String> = new.map(|(home, k)| (home.to_ascii_lowercase(), (*k).to_string())).collect();
    if moved.is_empty() && came.is_empty() {
        return;
    }
    let to = |e: &Entity| {
        let name = block_of(&e.kind)?;
        match old.by_name(name) {
            Some(b) => moved.get(&Arc::as_ptr(b)),
            None => came.get(&name.to_ascii_lowercase()),
        }
        .cloned()
    };
    let follow = |s: &mut EntityStore| s.modify_each(to, |e, name| set_block(&mut e.kind, &name));
    follow(&mut d.model);
    for l in d.layouts.iter_mut() {
        follow(&mut l.entities);
    }
    for b in d.blocks.values_mut().filter(|b| b.entities.iter().any(|e| to(e).is_some())) {
        follow(&mut Arc::make_mut(b).entities);
    }
}

/// Whether `a` and `b` are the objects of one layout or block, maybe edited since.
fn same_objects(a: &EntityStore, b: &EntityStore) -> bool {
    a.content_token() == b.content_token()
        || a.iter().next().is_some_and(|e| b.contains(e.handle))
        || a.last().is_some_and(|e| b.contains(e.handle))
        || b.iter().next().is_some_and(|e| a.contains(e.handle))
}

/// One layout or block: its key, the home its name gives it, and its objects.
struct Item<'a> {
    key: String,
    default: String,
    store: &'a EntityStore,
}

impl Item<'_> {
    fn home(&self) -> &str {
        self.store.home().unwrap_or(&self.default)
    }
}

fn layouts(d: &Drawing) -> Vec<Item<'_>> {
    d.layouts.iter().map(|l| Item { key: l.name.to_lowercase(), default: by_layout_name(&l.name), store: &l.entities }).collect()
}

fn blocks(d: &Drawing) -> Vec<Item<'_>> {
    d.blocks.iter().map(|(k, b)| Item { key: k.clone(), default: k.clone(), store: &b.entities }).collect()
}

/// The home of each of `now`, which was `before`: one renamed keeps its home, and no two share
/// one. `None` when all are right as they are.
fn settle<'a>(before: &[Item<'_>], now: &'a [Item<'_>]) -> Option<Vec<String>> {
    let was: HashMap<&str, &Item<'_>> = before.iter().map(|i| (i.key.as_str(), i)).collect();
    let stays = |i: &Item<'_>| was.get(i.key.as_str()).filter(|w| same_objects(w.store, i.store)).copied();
    let mut taken = HashSet::new();
    if now.iter().all(|i| stays(i).is_some_and(|w| w.home() == i.home()) && taken.insert(i.home())) {
        return None;
    }
    let mut homes: Vec<Option<String>> = vec![None; now.len()];
    let mut taken: HashSet<String> = HashSet::new();
    // First who still holds the objects a home had, then who names a home or has the name of one
    // that had it, then the rest.
    let kept: HashSet<&str> = now.iter().filter_map(stays).map(|w| w.key.as_str()).collect();
    let moved: Vec<&Item<'_>> = before.iter().filter(|w| !kept.contains(w.key.as_str())).collect();
    let rules: [&dyn Fn(&Item<'_>) -> Option<String>; 4] = [
        &|i| stays(i).map(|w| w.home().to_string()),
        &|i| moved.iter().find(|w| same_objects(w.store, i.store)).map(|w| w.home().to_string()),
        &|i| i.store.home().map(str::to_string),
        &|i| Some(was.get(i.key.as_str()).map_or_else(|| i.default.clone(), |w| w.home().to_string())),
    ];
    for rule in rules {
        for (i, home) in now.iter().zip(&mut homes).filter(|(_, h)| h.is_none()) {
            *home = rule(i).filter(|h| taken.insert(h.clone()));
        }
    }
    taken.extend(before.iter().map(|w| w.home().to_string()).chain(now.iter().map(|i| i.default.clone())));
    let mut next: HashMap<&str, usize> = HashMap::new();
    let mut fresh = |i: &'a Item<'_>| {
        let n = next.entry(i.default.as_str()).or_insert(1);
        loop {
            *n += 1;
            let home = format!("{}~{n}", i.default);
            if taken.insert(home.clone()) {
                break home;
            }
        }
    };
    Some(now.iter().zip(homes).map(|(i, home)| home.unwrap_or_else(|| fresh(i))).collect())
}

pub(crate) fn own(home: String, default: &str) -> Option<Arc<str>> {
    (home != default).then(|| home.into())
}

/// Gives the layouts of `d` the tab identities they have in `shown`: an undo step reads a layout
/// that someone else made on its own, and a view stays on it only when both know it for the same.
pub(crate) fn same_tabs(shown: &Drawing, d: &mut Arc<Drawing>) {
    if shown.layouts.len() == d.layouts.len()
        && shown.layouts.iter().zip(d.layouts.iter()).all(|(a, b)| Arc::ptr_eq(&a.tab_identity, &b.tab_identity))
    {
        return;
    }
    let tabs: HashMap<_, _> = shown.layouts.iter().map(|l| (of_layout(l), &l.tab_identity)).collect();
    if d.layouts.iter().all(|l| tabs.get(&of_layout(l)).is_none_or(|t| Arc::ptr_eq(t, &l.tab_identity))) {
        return;
    }
    for l in Arc::make_mut(d).layouts.iter_mut() {
        if let Some(&t) = tabs.get(&of_layout(l)) {
            l.tab_identity = t.clone();
        }
    }
}

/// Whether `d` has the layouts and blocks of `before` under the names they had. Quick, as it runs
/// before every command.
fn no_other_names(before: &Drawing, d: &Drawing) -> bool {
    let same = |a: &EntityStore, b: &EntityStore| a.home() == b.home() && same_objects(a, b);
    before.layouts.len() == d.layouts.len()
        && before.blocks.len() == d.blocks.len()
        && before.layouts.iter().zip(d.layouts.iter()).all(|(a, b)| std::ptr::eq(a, b) || a.name == b.name && same(&a.entities, &b.entities))
        && before.blocks.iter().zip(d.blocks.iter()).all(|((m, a), (n, b))| m == n && (Arc::ptr_eq(a, b) || same(&a.entities, &b.entities)))
}

/// Gives the layouts and blocks of `d` their homes. `before` is the drawing as the document has it.
pub(crate) fn settle_all(before: &Drawing, d: &mut Arc<Drawing>) {
    if no_other_names(before, d) {
        return;
    }
    let (in_layouts, in_blocks) = (settle(&layouts(before), &layouts(d)), settle(&blocks(before), &blocks(d)));
    if let Some(homes) = in_layouts {
        let same = d.layouts.iter().zip(&homes).all(|(l, h)| of_layout(l) == h.as_str());
        if !same {
            for (l, home) in Arc::make_mut(d).layouts.iter_mut().zip(homes) {
                l.entities.set_home(own(home, &by_layout_name(&l.name)));
            }
        }
    }
    if let Some(homes) = in_blocks {
        let wrong: Vec<(String, String)> =
            d.blocks.iter().zip(homes).filter(|((k, b), h)| of_block(k, b) != h).map(|((k, _), h)| (k.clone(), h)).collect();
        for (key, home) in wrong {
            if let Some(b) = Arc::make_mut(d).blocks.get_mut(&key) {
                Arc::make_mut(b).entities.set_home(own(home, &key));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawing(names: &[&str]) -> Arc<Drawing> {
        let layouts: Vec<Layout> = names.iter().zip(1..).map(|(n, i)| Layout::new(n, i)).collect();
        Arc::new(Drawing { layouts: layouts.into(), ..Drawing::default() })
    }

    fn homes(d: &Drawing) -> Vec<String> {
        d.layouts.iter().map(|l| of_layout(l).into_owned()).collect()
    }

    #[test]
    fn a_renamed_layout_keeps_its_home_and_its_old_name_gets_another() {
        let before = drawing(&["A"]);
        let mut d = before.clone();
        for l in Arc::make_mut(&mut d).layouts.iter_mut() {
            l.name = "B".into();
        }
        Arc::make_mut(&mut d).layouts.push(Layout::new("A", 2));
        settle_all(&before, &mut d);
        assert_eq!(homes(&d), ["a", "a~2"]);
        // Back to the first drawing: the same objects under the first name.
        let mut back = before.clone();
        settle_all(&d, &mut back);
        assert_eq!(homes(&back), ["a"]);
    }

    #[test]
    fn many_layouts_of_one_name_get_homes_in_one_go() {
        let mut d = drawing(&["A"; 20_000]);
        settle_all(&Drawing { layouts: Vec::new().into(), ..Drawing::default() }, &mut d);
        assert_eq!(homes(&d).into_iter().collect::<HashSet<_>>().len(), 20_000);
    }

    #[test]
    fn of_two_that_want_one_name_the_same_one_has_it_whatever_came_first() {
        let rows = [("a", "X"), ("b", "x"), ("x", "X"), ("c", "x (2)"), ("d", "D")];
        let shown = |order: &mut dyn Iterator<Item = &(&str, &str)>| {
            let mut homes = Homes::default();
            for (home, name) in order {
                homes.set(home, Some((*name).into()));
                homes.settle(LAYOUTS);
            }
            rows.map(|(home, _)| homes.name(home).unwrap_or_default().to_string())
        };
        assert_eq!(shown(&mut rows.iter()), ["X (3)", "x (4)", "X", "x (2)", "D"]);
        assert_eq!(shown(&mut rows.iter().rev()), shown(&mut rows.iter()));
    }

    #[test]
    fn many_that_want_one_name_get_theirs_in_one_go() {
        let mut homes = Homes::default();
        for i in 0..100_000 {
            homes.set(&format!("{i:06}"), Some("X".into()));
        }
        assert_eq!(homes.settle(BLOCKS).len(), 99_999);
        assert_eq!(homes.name("099999"), Some("X (100000)"));
    }
}
