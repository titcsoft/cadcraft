//! Presence bytes: where a person is in the drawing. The server relays them unread
//! (collab `spec/protocol.md` 4.3), at most 4 KiB.

use cadcraft_doc::Handle;
use cadcraft_doc::geom::Vec2;
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 4096;
/// The selected objects others see marked; a larger selection is cut here.
const MAX_SELECTED: usize = 100;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    /// The layout whose sheet the pointer is on; empty on the Model tab.
    pub layout: String,
    pub at: Vec2,
    pub selected: Vec<Handle>,
}

impl Presence {
    pub fn new(layout: &str, at: Vec2, selected: &[Handle]) -> Presence {
        Presence { layout: layout.into(), at, selected: selected.iter().take(MAX_SELECTED).copied().collect() }
    }

    /// Empty (no presence) for one that would not fit.
    pub fn to_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).ok().filter(|b| b.len() <= MAX_BYTES).unwrap_or_default()
    }

    /// `None` for bytes that are not a presence this schema writes.
    pub fn from_bytes(bytes: &[u8]) -> Option<Presence> {
        if bytes.len() > MAX_BYTES {
            return None;
        }
        let p: Presence = serde_json::from_slice(bytes).ok()?;
        (p.at.is_finite() && p.selected.len() <= MAX_SELECTED).then_some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presence_survives_its_bytes_and_garbage_reads_as_none() {
        let p = Presence::new("Layout1", Vec2::new(1.5, -2.0), &[Handle(0x1f), Handle(1 << 45)]);
        assert_eq!(Presence::from_bytes(&p.to_bytes()), Some(p));
        for bad in [&b""[..], b"\xff", b"{}", br#"{"layout":1,"at":{"x":0,"y":0},"selected":[]}"#] {
            assert_eq!(Presence::from_bytes(bad), None);
        }
    }
}
