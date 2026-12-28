//! What a drawing in a room must keep: the layers, styles, linetypes and blocks its objects name,
//! when another person deleted one, or this person took back making it, while someone used it.

use std::collections::HashSet;
use std::sync::Arc;

use cadcraft_doc::{Block, Drawing, EntityKind};

use super::blocks::purge::{Kind, candidates, scan_reads_everything};
use super::props::rename::follow_block;

const KINDS: [Kind; 8] =
    [Kind::Blocks, Kind::MleaderStyles, Kind::TableStyles, Kind::Dimstyles, Kind::MlineStyles, Kind::TextStyles, Kind::Layers, Kind::Linetypes];

/// The entries of `had` whose name is not in `now`, without case.
fn lost<'a, T>(had: &'a [T], now: &[T], name: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let names: HashSet<String> = now.iter().map(|x| name(x).to_ascii_lowercase()).collect();
    had.iter().filter(|x| !names.contains(&name(x).to_ascii_lowercase())).collect()
}

/// Where a room keeps `b`, whatever its name is now ([`cadcraft_doc::EntityStore::home`]).
fn home(b: &Block) -> &str {
    b.entities.home().unwrap_or(&b.name)
}

/// The blocks of `had` that `now` has under another name or not at all.
fn lost_blocks<'a>(had: &'a Drawing, now: &Drawing) -> Vec<&'a Arc<Block>> {
    let homes: HashSet<&str> = now.blocks.values().map(|b| home(b)).collect();
    had.blocks.values().filter(|b| now.block(&b.name).is_none() || !homes.contains(home(b))).collect()
}

/// The blocks, in lower case, that the contents of blocks name, but for those of the blocks `but`.
fn named_in_blocks(d: &Drawing, but: impl Fn(&str) -> bool) -> HashSet<String> {
    let mut names = HashSet::new();
    for e in d.blocks.iter().filter(|(k, _)| !but(k)).flat_map(|(_, b)| b.entities.iter()) {
        match &e.kind {
            EntityKind::Insert(i) => names.insert(i.block.to_ascii_lowercase()),
            EntityKind::MLeader(m) => m.block.as_ref().is_some_and(|b| names.insert(b.block.to_ascii_lowercase())),
            _ => false,
        };
    }
    names
}

/// Runs `$f!(kind, list)` for every table of [`KINDS`] that is a list.
macro_rules! each_list {
    ($f:ident) => {
        $f!(MleaderStyles, mleader_styles);
        $f!(TableStyles, table_styles);
        $f!(Dimstyles, dim_styles);
        $f!(MlineStyles, mline_styles);
        $f!(TextStyles, text_styles);
        $f!(Layers, layers);
        $f!(Linetypes, linetypes);
    };
}

/// A drawing with no layer, style, linetype or block, for [`remember`].
pub(crate) fn nothing() -> Drawing {
    let mut d = Drawing::default();
    d.blocks.clear();
    macro_rules! clear {
        ($kind:ident, $list:ident) => {
            d.$list.clear();
        };
    }
    each_list!(clear);
    d
}

/// The most deleted blocks [`remember`] keeps.
const MAX_BLOCKS: usize = 2000;

/// Adds to `lost_so_far` what `had` has and `now` lacks.
pub(crate) fn remember(lost_so_far: &mut Drawing, had: &Drawing, now: &Drawing) {
    let blocks = lost_blocks(had, now);
    if lost_so_far.blocks.len() + blocks.len() > MAX_BLOCKS {
        lost_so_far.blocks.clear();
    }
    for block in blocks {
        // Two can have had one name, one after the other.
        let other = lost_so_far.blocks.get(&block.name).is_some_and(|b| home(b) != home(block));
        let key = if other { format!("{}\u{1}{}", block.name, home(block)) } else { block.name.clone() };
        lost_so_far.blocks.insert(key, block.clone());
    }
    macro_rules! add {
        ($kind:ident, $list:ident) => {
            for x in lost(&had.$list, &now.$list, |x| x.name.as_str()) {
                lost_so_far.$list.retain(|o| !o.name.eq_ignore_ascii_case(&x.name));
                lost_so_far.$list.push(x.clone());
            }
        };
    }
    each_list!(add);
}

/// Whether `now` lacks a layer, style, linetype or block that `had` has.
fn lost_any(had: &Drawing, now: &Drawing) -> bool {
    let mut any = !lost_blocks(had, now).is_empty();
    macro_rules! check {
        ($kind:ident, $list:ident) => {
            any = any || !lost(&had.$list, &now.$list, |x| x.name.as_str()).is_empty();
        };
    }
    each_list!(check);
    any
}

/// Puts back into `d` what `had` has and `d` lacks, where something in `d` still names it. What
/// names a block that has another name in `d` now gets that name.
pub(crate) fn put_back(had: &Drawing, d: &mut Arc<Drawing>) {
    if !lost_any(had, d) || !scan_reads_everything(d) {
        return;
    }
    let mut to = Drawing::clone(d);
    let mut changed = false;
    let mut added: HashSet<(usize, String)> = HashSet::new();
    for block in lost_blocks(had, d) {
        let (home, name) = (home(block), &block.name);
        // What names a block that is gone names it by its home.
        let mut follow = |to: &mut Drawing, from: &str, name: &str| {
            let before = to.clone();
            if let Err(e) = follow_block(to, from, name, &|n| n.eq_ignore_ascii_case(from)) {
                log::warn!("co-editing: {from} is now {name}: {e}");
            }
            let any = *to != before;
            changed |= any;
            any
        };
        if let Some((now, _)) = d.blocks.iter().find(|(_, b)| self::home(b) == home) {
            follow(&mut to, name, now);
        } else if to.block(name).is_none() {
            if home != name && d.block(home).is_none() {
                follow(&mut to, home, name);
            }
            to.blocks.insert(name.clone(), block.clone());
            added.insert((0, name.to_ascii_lowercase()));
        } else if d.block(home).is_none() {
            // Its name is another block's now.
            let Some(free) = (2..).map(|n| format!("{name} ({n})")).find(|n| to.block(n).is_none()) else { continue };
            if follow(&mut to, home, &free) {
                let mut block = Block::clone(block);
                block.entities.set_home(Some(home.into()));
                block.name.clone_from(&free);
                to.blocks.insert(free, Arc::new(block));
            }
        }
    }
    macro_rules! add {
        ($kind:ident, $list:ident) => {
            let i = KINDS.iter().position(|k| *k == Kind::$kind).unwrap_or_default();
            for x in lost(&had.$list, &d.$list, |x| x.name.as_str()) {
                added.insert((i, x.name.to_ascii_lowercase()));
                to.$list.push(x.clone());
            }
        };
    }
    each_list!(add);
    // All of them are back; take out again what nothing names. One can be named only by another.
    loop {
        let mut unused: Vec<(usize, String)> = Vec::new();
        for (i, kind) in KINDS.into_iter().enumerate() {
            if added.iter().any(|(k, _)| *k == i) {
                unused.extend(candidates(&to, kind).into_iter().map(|n| (i, n.to_ascii_lowercase())).filter(|n| added.contains(n)));
            }
        }
        // One that only a block nobody inserts names counts as unused; that block needs it still.
        let named = named_in_blocks(&to, |name| added.contains(&(0, name.to_ascii_lowercase())));
        unused.retain(|(i, name)| *i != 0 || !named.contains(name));
        if unused.is_empty() {
            break;
        }
        let gone = |kind: Kind, name: &str| unused.iter().any(|(i, n)| KINDS.get(*i) == Some(&kind) && n.eq_ignore_ascii_case(name));
        to.blocks.retain(|k, _| !gone(Kind::Blocks, k));
        macro_rules! drop_unused {
            ($kind:ident, $list:ident) => {
                if unused.iter().any(|(i, _)| KINDS.get(*i) == Some(&Kind::$kind)) {
                    to.$list.retain(|x| !gone(Kind::$kind, &x.name));
                }
            };
        }
        each_list!(drop_unused);
        added.retain(|a| !unused.contains(a));
    }
    if changed || !added.is_empty() {
        *d = Arc::new(to);
    }
}
