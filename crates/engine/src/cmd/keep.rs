//! What a drawing in a room must keep: the layers, styles, linetypes and blocks its objects name,
//! when another person deleted one, or this person took back making it, while someone used it.

use std::collections::HashSet;
use std::sync::Arc;

use cadcraft_doc::{Block, Drawing};

use super::blocks::purge::{Kind, candidates, scan_reads_everything};
use super::props::rename::follow_block;

const KINDS: [Kind; 8] =
    [Kind::Blocks, Kind::MleaderStyles, Kind::TableStyles, Kind::Dimstyles, Kind::MlineStyles, Kind::TextStyles, Kind::Layers, Kind::Linetypes];

/// The entries of `had` whose name is not in `now`, without case.
fn lost<'a, T>(had: &'a [T], now: &[T], name: impl Fn(&T) -> &str) -> Vec<&'a T> {
    let names: HashSet<String> = now.iter().map(|x| name(x).to_ascii_lowercase()).collect();
    had.iter().filter(|x| !names.contains(&name(x).to_ascii_lowercase())).collect()
}

fn lost_blocks<'a>(had: &'a Drawing, now: &Drawing) -> Vec<(&'a String, &'a Arc<Block>)> {
    had.blocks.iter().filter(|(k, _)| !now.blocks.contains_key(k.as_str()) && now.block(k).is_none()).collect()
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
    for (key, block) in blocks {
        lost_so_far.blocks.insert(key.clone(), block.clone());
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
    let home = |k: &String, b: &Block| b.entities.home().map_or_else(|| k.clone(), str::to_string);
    for (key, block) in lost_blocks(had, d) {
        let now = d.blocks.iter().find(|(k, b)| home(k, b) == home(key, block)).map(|(k, _)| k.clone());
        match now {
            Some(now) => {
                let before = to.clone();
                if let Err(e) = follow_block(&mut to, key, &now) {
                    log::warn!("co-editing: {key} is now {now}: {e}");
                }
                changed |= to != before;
            }
            None => {
                to.blocks.insert(key.clone(), block.clone());
                added.insert((0, key.to_ascii_lowercase()));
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
