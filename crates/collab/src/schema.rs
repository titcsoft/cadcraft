//! Where a drawing lives in the Loro document (schema [`SCHEMA`]).
//!
//! Every container is a root map, so two replicas that write the same one concurrently merge.
//! Each entry holds text and the last writer of an entry wins, so two people who change different
//! objects, or the shape and the properties of one object, both keep their change.
//!
//! | Root | Holds |
//! | --- | --- |
//! | `meta` | `schema` (this number), and `start`, the header variables each person then keeps for themselves (the current layer, …) as they were in the seeded drawing. `base` is the SHA-256 of the file the room was seeded from, when a server keeps it ([`crate::Link::set_base`]) |
//! | `shape:<space>` | handle in hex → what the object is, as JSON. An object exists while it has an entry here |
//! | `look:<space>` | handle → its layer, colour, linetype and the other common properties, as JSON |
//! | `order:<space>` | handle → its place in the draw order ([`crate::order`]) |
//! | `table:<table>` | key → `<place> <record as JSON>` for each layer, style, block, layout, group, … ([`crate::tables`]) |
//!
//! `<space>` is `m` (model space), `p:<layout's home>` or `b:<block's home>` ([`crate::homes`]). The
//! home is also the key of a layout's or block's row, and what an insert, a multileader or a
//! dimension names its block by, so a rename changes the row alone. Loro takes no `/` and no NUL in
//! the name of a root, so they and `%` are written `%2F`, `%00` and `%25`.
//!
//! A replica gives new objects handles from a lane of its own ([`lane`]), so two people who draw
//! at once never use one handle for two objects. Names given by counting (`*U1`) start from the
//! lane too ([`Drawing::first_number`]).

use cadcraft_doc::{Drawing, HANDLE_LANE_BITS};

use crate::homes;

/// The CRDT schema version. A room written with another number is not opened.
pub const SCHEMA: u32 = 2;

pub(crate) const META: &str = "meta";
pub(crate) const SCHEMA_KEY: &str = "schema";
pub(crate) const START_KEY: &str = "start";
pub(crate) const BASE_KEY: &str = "base";

/// One collection of objects: model space, a layout's paper space or a block definition, by home.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum Space {
    Model,
    Layout(String),
    Block(String),
}

impl Space {
    pub fn all(d: &Drawing) -> Vec<Space> {
        let layouts = d.layouts.iter().map(|l| Space::Layout(homes::of_layout(l).into_owned()));
        let blocks = d.blocks.iter().map(|(k, b)| Space::Block(homes::of_block(k, b).into()));
        std::iter::once(Space::Model).chain(layouts).chain(blocks).collect()
    }

    fn name(&self) -> String {
        match self {
            Space::Model => "m".into(),
            Space::Layout(n) => format!("p:{}", escape(n)),
            Space::Block(n) => format!("b:{}", escape(n)),
        }
    }

    fn parse(text: &str) -> Option<Space> {
        match text.split_once(':') {
            None if text == "m" => Some(Space::Model),
            Some(("p", n)) => Some(Space::Layout(unescape(n))),
            Some(("b", n)) => Some(Space::Block(unescape(n))),
            _ => None,
        }
    }

    pub fn shape(&self) -> String {
        format!("shape:{}", self.name())
    }
    pub fn look(&self) -> String {
        format!("look:{}", self.name())
    }
    pub fn order(&self) -> String {
        format!("order:{}", self.name())
    }
}

fn escape(name: &str) -> String {
    name.replace('%', "%25").replace('/', "%2F").replace('\0', "%00")
}

fn unescape(name: &str) -> String {
    name.replace("%00", "\0").replace("%2F", "/").replace("%25", "%")
}

pub(crate) fn table(name: &str) -> String {
    format!("table:{name}")
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Root {
    Meta,
    Objects(Space),
    Table(String),
}

pub(crate) fn parse_root(name: &str) -> Option<Root> {
    if name == META {
        return Some(Root::Meta);
    }
    let (kind, rest) = name.split_once(':')?;
    match kind {
        "shape" | "look" | "order" => Space::parse(rest).map(Root::Objects),
        "table" => Some(Root::Table(rest.into())),
        _ => None,
    }
}

const LANES: u64 = 1 << 20;

/// The first handle a replica gives out: 2^40 handles for each of 2^20 lanes, above any handle a
/// drawing file reaches by counting and below [`cadcraft_doc::HANDLE_LIMIT`].
pub(crate) fn lane(peer: u64) -> u64 {
    (peer % LANES + 1) << HANDLE_LANE_BITS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_names_parse_back() {
        for space in [Space::Model, Space::Layout("A/1: plan".into()), Space::Block("*U3".into()), Space::Block("50%2F/x".into())] {
            for root in [space.shape(), space.look(), space.order()] {
                assert_eq!(parse_root(&root), Some(Root::Objects(space.clone())), "{root}");
                assert!(!root.contains('/'));
            }
        }
        assert_eq!(parse_root("table:layers"), Some(Root::Table("layers".into())));
        assert_eq!(parse_root("shape:x:y"), None);
    }

    #[test]
    fn the_last_lane_ends_below_the_handle_limit() {
        assert!(lane(LANES - 1) + (1 << HANDLE_LANE_BITS) < cadcraft_doc::HANDLE_LIMIT);
    }
}
