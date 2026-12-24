//! CADCraft's side of real-time co-editing: a Loro CRDT document kept beside the
//! [`cadcraft_doc::Drawing`], not in its place. A [`Replica`] holds the document and the drawing
//! it last matched; [`Replica::flush`] writes what the drawing changed since, comparing the two
//! copy-on-write snapshots, and [`Replica::apply`] takes what other replicas wrote into the
//! drawing and into its undo steps. [`schema`] says where each part of a drawing lives in the
//! document.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

pub use loro;

mod homes;
mod link;
mod order;
mod presence;
mod replica;
pub mod schema;
mod tables;

pub use link::{Error, Link};
pub use presence::Presence;
pub use replica::{Applied, Replica, difference, left_out};
pub use schema::SCHEMA;
