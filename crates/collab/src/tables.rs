//! The parts of a drawing that are not objects, as rows of text: each layer, style, block,
//! layout, group, … is one row, and so is each header variable and each single setting.

use std::collections::HashMap;
use std::sync::Arc;

use cadcraft_doc::{Block, Drawing, HVal, Handle, Layout, ParametricSettings};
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
    keyed(items, |x| name(x).to_lowercase(), json)
}

/// Rows keyed by `key`; a repeated one gets a number.
fn keyed<'a, T: 'a>(items: impl Iterator<Item = &'a T>, key: impl Fn(&T) -> String, json: impl Fn(&T) -> String) -> Rows {
    let mut seen = HashMap::<String, usize>::new();
    items
        .map(|x| {
            let key = key(x);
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

fn block_row(key: &str, b: &Block) -> String {
    let record = json(b);
    match record.strip_prefix('{').filter(|_| b.name != key) {
        Some(rest) => format!("{{\"key\":{},{rest}", serde_json::Value::from(key)),
        None => record,
    }
}

/// Blocks have no order of their own; by home, a rename moves no row.
fn block_rows(d: &Drawing) -> Rows {
    let mut rows: Rows = d.blocks.iter().map(|(k, b)| (homes::of_block(k, b).into(), block_row(k, b))).collect();
    rows.sort();
    rows
}

/// `record`, a row of layouts or blocks, with another name.
pub(crate) fn renamed(table: &str, record: &str, name: &str) -> Option<String> {
    if table == homes::LAYOUTS {
        let mut l: Layout = serde_json::from_str(record).ok()?;
        l.name = name.into();
        return Some(json(&l));
    }
    let mut b: Block = serde_json::from_str(record).ok()?;
    b.name = name.into();
    Some(json(&b))
}

fn same_layouts(a: &Drawing, b: &Drawing) -> bool {
    let same = |x: &Layout, y: &Layout| std::ptr::eq(x, y) || homes::of_layout(x) == homes::of_layout(y) && json(x) == json(y);
    a.layouts.len() == b.layouts.len() && a.layouts.iter().zip(b.layouts.iter()).all(|(x, y)| same(x, y))
}

fn same_blocks(a: &Drawing, b: &Drawing) -> bool {
    let same = |m: &str, x: &Arc<Block>, n: &str, y: &Arc<Block>| {
        m == n && (Arc::ptr_eq(x, y) || homes::of_block(m, x) == homes::of_block(n, y) && block_row(m, x) == block_row(n, y))
    };
    a.blocks.len() == b.blocks.len() && a.blocks.iter().zip(b.blocks.iter()).all(|((m, x), (n, y))| same(m, x, n, y))
}

/// Rows of layouts are keyed by home.
fn set_layouts(d: &mut Drawing, rows: &Rows) {
    let mut old: HashMap<String, Layout> = HashMap::new();
    for l in Vec::from(std::mem::take(&mut d.layouts)) {
        old.entry(homes::of_layout(&l).into_owned()).or_insert(l);
    }
    let read: Vec<Layout> = rows
        .iter()
        .filter_map(|(home, v)| {
            let mut l: Layout = read(homes::LAYOUTS, home, v)?;
            // What a layout's row does not hold: its objects, which are entries of their own, and
            // what only this session or the file knows.
            if let Some(o) = old.remove(home) {
                l.entities = o.entities;
                l.ucs_previous = o.ucs_previous;
                l.tab_identity = o.tab_identity;
            }
            l.entities.set_home(homes::own(home.clone(), &homes::by_layout_name(&l.name)));
            Some(l)
        })
        .collect();
    d.layouts = read.into();
}

/// Rows of blocks are keyed by home.
fn set_blocks(d: &mut Drawing, rows: &Rows) {
    let old = std::mem::take(&mut d.blocks);
    let by_home: HashMap<&str, (&String, &Arc<Block>)> = old.iter().map(|(k, b)| (homes::of_block(k, b), (k, b))).collect();
    d.blocks = rows
        .iter()
        .filter_map(|(home, v)| {
            let was = by_home.get(home.as_str());
            if let Some((k, h)) = was.filter(|(k, h)| block_row(k, h) == *v) {
                return Some(((*k).clone(), (*h).clone()));
            }
            let mut b: Block = read(homes::BLOCKS, home, v)?;
            let key = homes::name_in(v)?;
            if let Some((_, h)) = was {
                b.entities = h.entities.clone();
                b.xref_stamp = h.xref_stamp;
            }
            b.entities.set_home(homes::own(home.clone(), &key));
            Some((key, Arc::new(b)))
        })
        .collect();
}

/// The row of each parametric setting has this before the setting's name.
const PARAMETRIC: &str = "parametric.";

/// The settings that are not at their default. A row for each default would be new to the room at a
/// person's first change of any setting, and would take back what another person set at once.
fn parametric_settings(d: &Drawing) -> Rows {
    let json = |s: &ParametricSettings| serde_json::to_value(s).ok();
    let (Some(serde_json::Value::Object(settings)), Some(default)) = (json(&d.parametric.settings), json(&ParametricSettings::default())) else {
        return Vec::new();
    };
    let own = settings.into_iter().filter(|(name, v)| default.get(name) != Some(v));
    own.map(|(name, v)| (format!("{PARAMETRIC}{name}"), v.to_string())).collect()
}

fn set_parametric_settings(d: &mut Drawing, rows: &Rows) {
    d.parametric.settings = ParametricSettings::default();
    let Ok(serde_json::Value::Object(mut settings)) = serde_json::to_value(&d.parametric.settings) else { return };
    for (key, v) in rows {
        let Some(name) = key.strip_prefix(PARAMETRIC) else { continue };
        let Some(v) = read("rest", key, v) else { continue };
        let was = settings.insert(name.to_string(), v);
        match serde_json::from_value(serde_json::Value::Object(settings.clone())) {
            Ok(read) => d.parametric.settings = read,
            Err(e) => {
                log::warn!("co-editing passes over rest {key}: {e}");
                match was {
                    Some(was) => settings.insert(name.to_string(), was),
                    None => settings.remove(name),
                };
            }
        }
    }
}

/// Settings the drawing has one of.
fn rest(d: &Drawing) -> Rows {
    let mut rows = parametric_settings(d);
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
    set_parametric_settings(d, rows);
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
    Table {
        name: "parameters",
        same: |a, b| a.parametric.parameters == b.parametric.parameters,
        rows: |d| keyed(d.parametric.parameters.iter(), |x| x.name.clone(), json),
        set: |d, rows| d.parametric.parameters = rows.iter().filter_map(|(k, v)| read("parameters", k, v)).collect(),
    },
    Table {
        name: "layouts",
        same: same_layouts,
        rows: |d| d.layouts.iter().map(|l| (homes::of_layout(l).into_owned(), json(l))).collect(),
        set: set_layouts,
    },
    Table { name: "blocks", same: same_blocks, rows: block_rows, set: set_blocks },
    Table {
        name: "rest",
        same: |a, b| a.parametric.settings == b.parametric.settings && a.model_page == b.model_page && a.model_layout_flags == b.model_layout_flags,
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
