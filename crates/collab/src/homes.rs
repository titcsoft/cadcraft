//! Where a layout's or block's objects are kept in the document: its home.
//!
//! The home is the name the layout or block had when it was first written, and it stays when it is
//! renamed. So a rename moves no object: whoever draws in it under the old name at that moment, or
//! goes back to a step that has the old name, still means the same objects. The drawing carries it
//! in the object store ([`EntityStore::home`]) when it differs from the name.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use cadcraft_doc::{Block, Drawing, EntityStore, Layout};
use serde::Deserialize;

pub(crate) const LAYOUTS: &str = "layouts";
pub(crate) const BLOCKS: &str = "blocks";

/// The home a layout has when nothing says otherwise. Names are case-insensitive.
fn by_layout_name(name: &str) -> String {
    name.to_lowercase()
}

pub(crate) fn of_layout(l: &Layout) -> Cow<'_, str> {
    l.entities.home().map_or_else(|| by_layout_name(&l.name).into(), Cow::Borrowed)
}

pub(crate) fn of_block<'a>(key: &'a str, b: &'a Block) -> &'a str {
    b.entities.home().unwrap_or(key)
}

/// `record` with the home of `store`, when it has one of its own.
pub(crate) fn with_home(record: String, store: &EntityStore) -> String {
    match (store.home(), record.strip_prefix('{')) {
        (Some(home), Some(rest)) => format!("{{\"home\":{},{rest}", serde_json::Value::from(home)),
        _ => record,
    }
}

#[derive(Deserialize)]
struct Names {
    name: String,
    #[serde(default)]
    home: Option<String>,
}

/// The home a row of `table` names, and whether it names one of its own. `None` for a row that
/// does not read.
pub(crate) fn of_row(table: &str, key: &str, record: &str) -> Option<(String, bool)> {
    let names: Names = serde_json::from_str(record).ok()?;
    let own = names.home.is_some();
    let home = names.home.unwrap_or_else(|| if table == LAYOUTS { by_layout_name(&names.name) } else { key.into() });
    Some((home, own))
}

/// The homes of the rows of `table` in `d`, in the order of its rows.
pub(crate) fn of_table(table: &str, d: &Drawing) -> Option<Vec<String>> {
    match table {
        LAYOUTS => Some(d.layouts.iter().map(|l| of_layout(l).into_owned()).collect()),
        BLOCKS => Some(d.blocks.iter().map(|(k, b)| of_block(k, b).to_string()).collect()),
        _ => None,
    }
}

/// The document's rows of one table: key → home, and whether the row names it itself.
pub(crate) type Homes = BTreeMap<String, (String, bool)>;

/// The rows passed over because another row has the same home: two people renamed one layout or
/// block at once. Everyone keeps the same one.
pub(crate) fn passed_over(rows: &Homes) -> HashSet<String> {
    let mut best: HashMap<&str, (bool, &str)> = HashMap::new();
    let mut out = HashSet::new();
    for (key, (home, own)) in rows {
        let this = (!*own, key.as_str());
        match best.get_mut(home.as_str()) {
            None => {
                best.insert(home, this);
            }
            Some(b) => {
                let loser = if this < *b { std::mem::replace(b, this) } else { this };
                out.insert(loser.1.to_string());
            }
        }
    }
    out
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
fn settle(before: &[Item<'_>], now: &[Item<'_>]) -> Option<Vec<String>> {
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
    let mut out = Vec::with_capacity(now.len());
    for (i, home) in now.iter().zip(homes) {
        out.push(home.unwrap_or_else(|| {
            let mut n = 2usize;
            loop {
                let fresh = format!("{}~{n}", i.default);
                let free = !before.iter().any(|w| w.home() == fresh) && !now.iter().any(|o| o.default == fresh);
                if free && taken.insert(fresh.clone()) {
                    break fresh;
                }
                n += 1;
            }
        }));
    }
    Some(out)
}

fn own(home: String, default: &str) -> Option<Arc<str>> {
    (home != default).then(|| home.into())
}

/// Gives the layouts and blocks of `d` their homes. `before` is the drawing as the document has it.
pub(crate) fn settle_all(before: &Drawing, d: &mut Arc<Drawing>) {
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
        of_table(LAYOUTS, d).unwrap_or_default()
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
    fn of_two_rows_with_one_home_the_same_one_is_passed_over_whoever_looks() {
        let row = |key: &str, home: &str, own| (key.to_string(), (home.to_string(), own));
        let rows: Homes = [row("a", "a", false), row("c", "a", true), row("b", "a", true), row("d", "d", false)].into();
        assert_eq!(passed_over(&rows), ["a".to_string(), "c".to_string()].into());
    }
}
