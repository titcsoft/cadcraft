//! The parts of a drawing that are not objects, as rows of text: each layer, style, block,
//! layout, group, … is one row, and so is each header variable and each single setting.

use std::collections::HashMap;
use std::sync::Arc;

use cadcraft_doc::{Block, Drawing, HVal, Handle, Layout};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::homes;

/// Header variables that say how one person works, not what the drawing is: each person in a room
/// keeps their own.
const OWN_VARS: &[&str] = &[
    "ANGBASE",
    "ANGDIR",
    "CANNOSCALE",
    "CECOLOR",
    "CELTSCALE",
    "CELTYPE",
    "CELWEIGHT",
    "CETRANSPARENCY",
    "CLAYER",
    "CMLEADERSTYLE",
    "CMLJUST",
    "CMLSCALE",
    "CMLSTYLE",
    "CTAB",
    "CTABLESTYLE",
    "CVPORT",
    "DIMSTYLE",
    "HANDSEED",
    "ORTHOMODE",
    "TDCREATE",
    "TDINDWG",
    "TDUPDATE",
    "TDUSRTIMER",
    "TEXTSIZE",
    "TEXTSTYLE",
    "TILEMODE",
    "VIEWCTR",
    "VIEWSIZE",
];

fn own(var: &str) -> bool {
    OWN_VARS.contains(&var)
}

/// The header variables [`OWN_VARS`] names, for people who join to start from.
pub(crate) fn start(d: &Drawing) -> String {
    let vars: Vec<(&String, &HVal)> = d.header.vars.iter().filter(|(k, _)| own(k)).collect();
    serde_json::to_string(&vars).unwrap_or_default()
}

pub(crate) fn set_start(d: &mut Drawing, text: &str) {
    let vars: Vec<(String, HVal)> = serde_json::from_str(text).unwrap_or_default();
    d.header.vars.extend(vars.into_iter().filter(|(k, _)| own(k)));
}

/// Rows of one table by key, in the table's order.
pub(crate) type Rows = Vec<(String, String)>;

pub(crate) struct Table {
    pub name: &'static str,
    /// Whether two drawings hold the same rows.
    pub same: fn(&Drawing, &Drawing) -> bool,
    pub rows: fn(&Drawing) -> Rows,
    /// Replaces the rows; one that does not read is left out.
    pub set: fn(&mut Drawing, &Rows),
}

fn json<T: Serialize>(v: &T) -> String {
    serde_json::to_string(v).unwrap_or_else(|e| {
        log::warn!("co-editing leaves out a record that is not JSON: {e}");
        String::new()
    })
}

fn read<T: DeserializeOwned>(table: &str, key: &str, text: &str) -> Option<T> {
    serde_json::from_str(text).map_err(|e| log::warn!("co-editing passes over {table} {key}: {e}")).ok()
}

/// Rows keyed by name in lower case (names are case-insensitive); a repeated name gets a number.
fn named<'a, T: 'a>(items: impl Iterator<Item = &'a T>, name: impl Fn(&T) -> String, json: impl Fn(&T) -> String) -> Rows {
    let mut seen = HashMap::<String, usize>::new();
    items
        .map(|x| {
            let key = name(x).to_lowercase();
            let n = seen.entry(key.clone()).or_default();
            *n += 1;
            (if *n == 1 { key } else { format!("{key}\u{1}{n}") }, json(x))
        })
        .collect()
}

macro_rules! list {
    ($field:ident, $name:expr) => {
        Table {
            name: stringify!($field),
            same: |a, b| a.$field == b.$field,
            rows: |d| named(d.$field.iter(), $name, json),
            set: |d, rows| {
                let read: Vec<_> = rows.iter().filter_map(|(k, v)| read(stringify!($field), k, v)).collect();
                d.$field = read.into();
            },
        }
    };
}

fn layout_row(l: &Layout) -> String {
    homes::with_home(json(l), &l.entities)
}

fn block_row(b: &Block) -> String {
    homes::with_home(json(b), &b.entities)
}

fn same_layouts(a: &Drawing, b: &Drawing) -> bool {
    a.layouts.len() == b.layouts.len() && a.layouts.iter().zip(b.layouts.iter()).all(|(x, y)| std::ptr::eq(x, y) || layout_row(x) == layout_row(y))
}

fn same_blocks(a: &Drawing, b: &Drawing) -> bool {
    a.blocks.len() == b.blocks.len()
        && a.blocks.iter().zip(b.blocks.iter()).all(|((m, x), (n, y))| m == n && (Arc::ptr_eq(x, y) || block_row(x) == block_row(y)))
}

fn set_layouts(d: &mut Drawing, rows: &Rows) {
    let mut old: Vec<Layout> = std::mem::take(&mut d.layouts).into();
    let read: Vec<Layout> = rows
        .iter()
        .filter_map(|(k, v)| {
            let mut l: Layout = read(homes::LAYOUTS, k, v)?;
            let (home, own) = homes::of_row(homes::LAYOUTS, k, v)?;
            // What a layout's row does not hold: its objects, which are entries of their own, and
            // what only this session or the file knows.
            if let Some(o) = old.iter_mut().find(|o| homes::of_layout(o) == home.as_str()) {
                l.entities = std::mem::take(&mut o.entities);
                l.ucs_previous = std::mem::take(&mut o.ucs_previous);
            }
            l.entities.set_home(own.then(|| home.into()));
            Some(l)
        })
        .collect();
    d.layouts = read.into();
}

fn set_blocks(d: &mut Drawing, rows: &Rows) {
    let old = std::mem::take(&mut d.blocks);
    let by_home: HashMap<&str, &Arc<Block>> = old.iter().map(|(k, b)| (homes::of_block(k, b), b)).collect();
    d.blocks = rows
        .iter()
        .filter_map(|(k, v)| {
            if let Some(h) = old.get(k.as_str()).filter(|h| block_row(h) == *v) {
                return Some((k.clone(), h.clone()));
            }
            let mut b: Block = read(homes::BLOCKS, k, v)?;
            let (home, own) = homes::of_row(homes::BLOCKS, k, v)?;
            if let Some(h) = by_home.get(home.as_str()) {
                b.entities = h.entities.clone();
                b.xref_stamp = h.xref_stamp;
            }
            b.entities.set_home(own.then(|| home.into()));
            Some((k.clone(), Arc::new(b)))
        })
        .collect();
}

/// Settings the drawing has one of.
fn rest(d: &Drawing) -> Rows {
    let mut rows = vec![("parametric".to_string(), json(&d.parametric))];
    if let Some(p) = &d.model_page {
        rows.push(("model_page".into(), json(p)));
    }
    if let Some(f) = &d.model_layout_flags {
        rows.push(("model_layout_flags".into(), json(f)));
    }
    rows
}

fn set_rest(d: &mut Drawing, rows: &Rows) {
    let of = |key: &str| rows.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
    d.parametric = of("parametric").and_then(|v| read("rest", "parametric", v)).unwrap_or_default();
    d.model_page = of("model_page").and_then(|v| read("rest", "model_page", v));
    d.model_layout_flags = of("model_layout_flags").and_then(|v| read("rest", "model_layout_flags", v));
}

pub(crate) const TABLES: &[Table] = &[
    Table {
        name: "header",
        same: |a, b| a.header == b.header,
        rows: |d| d.header.vars.iter().filter(|(k, _)| !own(k)).map(|(k, v)| (k.clone(), json(v))).collect(),
        set: |d, rows| {
            d.header.vars.retain(|k, _| own(k));
            d.header.vars.extend(rows.iter().filter(|(k, _)| !own(k)).filter_map(|(k, v)| Some((k.clone(), read("header", k, v)?))));
        },
    },
    list!(linetypes, |x| x.name.clone()),
    list!(layers, |x| x.name.clone()),
    list!(text_styles, |x| x.name.clone()),
    list!(dim_styles, |x| x.name.clone()),
    list!(mleader_styles, |x| x.name.clone()),
    list!(table_styles, |x| x.name.clone()),
    list!(mline_styles, |x| x.name.clone()),
    list!(plot_style_tables, |x| x.name.clone()),
    list!(page_setups, |x| x.name.clone()),
    list!(scales, |x| x.name.clone()),
    list!(ucss, |x| x.name.clone()),
    list!(views, |x| x.name.clone()),
    list!(layer_states, |x| x.name.clone()),
    list!(groups, |x| x.name.clone()),
    list!(constraints, |x| x.id.to_string()),
    Table { name: "layouts", same: same_layouts, rows: |d| named(d.layouts.iter(), |l| l.name.clone(), layout_row), set: set_layouts },
    Table { name: "blocks", same: same_blocks, rows: |d| d.blocks.iter().map(|(k, b)| (k.clone(), block_row(b))).collect(), set: set_blocks },
    Table {
        name: "rest",
        same: |a, b| a.parametric == b.parametric && a.model_page == b.model_page && a.model_layout_flags == b.model_layout_flags,
        rows: rest,
        set: set_rest,
    },
];

pub(crate) fn table(name: &str) -> Option<&'static Table> {
    TABLES.iter().find(|t| t.name == name)
}

pub(crate) fn hex(h: Handle) -> String {
    format!("{:x}", h.0)
}

pub(crate) fn unhex(text: &str) -> Option<Handle> {
    u64::from_str_radix(text, 16).ok().map(Handle)
}
