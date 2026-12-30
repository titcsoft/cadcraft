//! Co-editing an open drawing in a room: the engine's side of `cadcraft-collab`.
//!
//! The drawing's [`Replica`] is kept in the session beside the open drawings. The host calls
//! [`Session::collab_sync`] every frame: it writes what this person changed since into the room's
//! document and takes in what others wrote. Nothing is written while a command, a LISP routine or
//! an in-place edit is under way, so what is cancelled is never sent; others' changes still come
//! in, except in the Block Editor and REFEDIT, which show another drawing.
//!
//! Undo stays the drawing's own stack of earlier drawings. What others write goes into every one
//! of them too, so a step back takes back only what this person did, and leaves an object alone
//! once someone else has changed it since. A layer, style or block that objects still name when
//! someone deletes it, or takes back making it, is put back.

use std::sync::Arc;

use cadcraft_collab::Replica;
pub use cadcraft_collab::{Error, Link, Presence, SCHEMA};
use cadcraft_doc::{Drawing, Handle, Space};

use crate::cmd::keep::{nothing, put_back, remember};
use crate::{CommandSpec, DocState, EngineError, Result, Session};

/// Undo steps a drawing in a room keeps: others' changes go into each.
const ROOM_UNDO: usize = 100;

const READ_ONLY: &str = "you can only view this shared drawing";

#[derive(Debug)]
pub(crate) struct Room {
    doc: u64,
    replica: Replica,
    read_only: bool,
    stopped: Option<String>,
    /// The layers, styles, linetypes and blocks that were deleted or renamed: something may still
    /// come in that names one, or name it again after a step back or forward ([`put_back`]).
    lost: Drawing,
    /// Whether something came in since the last look at what names them.
    came_in: bool,
    /// The drawing before the first change that came in since names were last parted
    /// ([`cadcraft_constraints::part_shared_names`]), which waits for the end of a command.
    before: Option<Arc<Drawing>>,
}

fn refused(e: &Error) -> EngineError {
    EngineError::Other(e.to_string())
}

impl Session {
    fn room(&self, doc: u64) -> Option<&Room> {
        self.rooms.iter().find(|r| r.doc == doc)
    }

    /// Writes the active drawing into the empty room `link` and co-edits it from then on. Returns
    /// what the room leaves out: it stays in this drawing, and nobody else sees it.
    pub fn collab_seed(&mut self, link: Link) -> Result<Vec<String>> {
        let st = self.state_mut()?;
        if st.block_edit.is_some() || st.doc.refedit.is_some() {
            return Err(EngineError::Other("close the Block Editor or REFEDIT before sharing the drawing".into()));
        }
        let left_out = cadcraft_collab::left_out(&st.doc);
        let replica = Replica::seed(link, &mut st.doc).map_err(|e| refused(&e))?;
        let first = replica.first_handle();
        Arc::make_mut(&mut st.doc).take_lane(first);
        let doc = st.uid;
        self.rooms.push(Room { doc, replica, read_only: false, stopped: None, lost: nothing(), came_in: false, before: None });
        Ok(left_out)
    }

    /// Opens the drawing `link` holds and co-edits it. Returns its index in [`Session::docs`].
    pub fn collab_join(&mut self, link: Link, title: &str) -> Result<usize> {
        let (replica, drawing) = Replica::join(link).map_err(|e| refused(&e))?;
        // What waits for input goes on in the drawing shown, and would go back to its own there.
        if self.running.is_some() || self.lisp_waiting() {
            self.cancel();
        }
        let mut st = DocState::new(Arc::unwrap_or_clone(drawing), title, None);
        // The replica compares by address first; start from the drawing it holds.
        st.saved = st.doc.clone();
        let doc = st.uid;
        self.docs.push(st);
        self.active = self.docs.len() - 1;
        self.doc_epoch += 1;
        self.rooms.push(Room { doc, replica, read_only: false, stopped: None, lost: nothing(), came_in: false, before: None });
        Ok(self.active)
    }

    /// Why co-editing `doc` stopped; it is then read-only.
    pub fn collab_stopped(&self, doc: u64) -> Option<&str> {
        self.room(doc)?.stopped.as_deref()
    }

    pub fn collab_set_read_only(&mut self, doc: u64, read_only: bool) {
        if let Some(r) = self.rooms.iter_mut().find(|r| r.doc == doc) {
            r.read_only = read_only;
        }
    }

    /// Whether the active drawing is in a room that lets this person only read.
    pub fn collab_read_only(&self) -> bool {
        self.try_state().and_then(|s| self.room(s.uid)).is_some_and(|r| r.read_only || r.stopped.is_some())
    }

    /// Why `spec` can't run on the active drawing.
    pub(crate) fn collab_refusal(&self, spec: &CommandSpec) -> Option<&'static str> {
        (spec.undoable && self.collab_read_only()).then_some(READ_ONLY)
    }

    /// Before a command, a LISP routine, an undo or a redo: what the last one renamed keeps its place
    /// in the room ([`Replica::settle_names`]), in the step back that is made now too. They can follow
    /// each other without a sync between them. A routine makes one step, at its end.
    pub(crate) fn collab_settle_names(&mut self) {
        if self.lisp_groups_undo() {
            return;
        }
        let Some(st) = self.docs.get_mut(self.active) else { return };
        let editing = st.block_edit.is_some() || st.doc.refedit.is_some();
        if let Some(room) = self.rooms.iter().find(|r| r.doc == st.uid && !editing && !r.read_only && r.stopped.is_none()) {
            room.replica.settle_names(&mut st.doc);
        }
    }

    /// Where this person is in `doc`.
    pub fn collab_presence(&self, doc: u64) -> Option<Presence> {
        self.room(doc)?;
        let st = self.docs.iter().find(|d| d.uid == doc)?;
        let layout = match &st.space {
            Space::Model => "",
            Space::Paper(n) => n.as_str(),
        };
        Some(Presence::new(layout, self.cursor, &st.selection))
    }

    /// Sends what changed here and takes in what others changed, in every drawing in a room.
    pub fn collab_sync(&mut self) {
        let mut rooms = std::mem::take(&mut self.rooms);
        rooms.retain(|r| self.docs.iter().any(|d| d.uid == r.doc));
        for room in &mut rooms {
            if let Err(e) = self.sync_room(room) {
                room.stopped = Some(e.to_string());
            }
        }
        self.rooms = rooms;
    }

    fn sync_room(&mut self, room: &mut Room) -> std::result::Result<(), Error> {
        let busy = self.running.is_some() || self.suspended.is_some() || self.lisp_groups_undo();
        let Some(i) = self.docs.iter().position(|d| d.uid == room.doc) else { return Ok(()) };
        let busy = busy && i == self.active;
        let Some(st) = self.docs.get_mut(i) else { return Ok(()) };
        if room.stopped.is_some() || st.block_edit.is_some() || st.doc.refedit.is_some() {
            return Ok(());
        }
        if !busy {
            if room.read_only {
                // Past the refused commands (a grip dragged, a palette's field): back to the room's.
                if !Arc::ptr_eq(&st.doc, room.replica.synced()) {
                    st.restore_drawing(room.replica.synced().clone());
                    st.revision += 1;
                }
            } else {
                // First, so that a block renamed here is not taken for a deleted one.
                room.replica.settle_names(&mut st.doc);
                // An Undo brings back the name a constraint had, too.
                let part = room.before.is_some() || !Arc::ptr_eq(&st.doc, room.replica.synced());
                if room.came_in || part {
                    room.came_in = false;
                    // A step back can take away a layer, style or block another person has used
                    // since.
                    put_back(room.replica.synced(), &mut st.doc);
                    put_back(&room.lost, &mut st.doc);
                    remember(&mut room.lost, room.replica.synced(), &st.doc);
                }
                if part && cadcraft_constraints::part_shared_names(&mut st.doc, room.replica.synced(), room.before.take().as_deref()) {
                    st.revision += 1;
                }
                room.replica.flush(&mut st.doc)?;
            }
        }
        let running = [&mut self.running, &mut self.suspended]
            .into_iter()
            .flatten()
            .filter(|r| r.doc_uid == room.doc)
            .flat_map(|r| [&mut r.before, &mut r.started].into_iter().chain(r.machine.goes_back_to()));
        if let Some(extra) = st.undo.len().checked_sub(ROOM_UNDO) {
            st.undo.drain(..extra);
        }
        let before = st.doc.clone();
        let steps = st.undo.iter_mut().chain(&mut st.redo).map(|s| &mut s.doc);
        let routine = Self::lisp_goes_back_to(&mut self.lisp, room.doc);
        let applied = room.replica.apply(&mut st.doc, steps.chain(running).chain(routine))?;
        if applied.changed {
            remember(&mut room.lost, &before, &st.doc);
            room.came_in = true;
            st.follow_layout(&before);
            let gone = |h: &Handle| applied.removed.contains(h);
            st.selection.retain(|h| !gone(h));
            st.previous_selection.retain(|h| !gone(h));
            if st.mspace.as_ref().is_some_and(gone) {
                st.mspace = None;
            }
            st.revision += 1;
            self.doc_epoch += 1;
            if !room.read_only {
                room.before.get_or_insert(before);
            }
            for r in [&mut self.running, &mut self.suspended].into_iter().flatten().filter(|r| r.doc_uid == room.doc) {
                r.machine.others_wrote(&st.doc, &applied.written);
            }
            self.notify_doc_edited(room.doc);
        }
        if !busy
            && let Some(before) = room.before.take()
            && let Some(st) = self.docs.get_mut(i)
            && cadcraft_constraints::part_shared_names(&mut st.doc, room.replica.synced(), Some(&before))
        {
            st.revision += 1;
            room.replica.flush(&mut st.doc)?;
        }
        if !busy && let Some(st) = self.docs.get_mut(i) {
            // The room keeps the drawing: closing it loses nothing the page has not been told of.
            st.saved = st.doc.clone();
        }
        Ok(())
    }

    /// Where the drawing kept in step differs from the room's read afresh, for tests.
    pub fn collab_check(&self, doc: u64) -> Option<String> {
        let room = self.room(doc)?;
        let st = self.docs.iter().find(|d| d.uid == doc)?;
        let fresh = match room.replica.materialize() {
            Ok(d) => d,
            Err(e) => return Some(e.to_string()),
        };
        cadcraft_collab::difference(&fresh, &st.doc)
    }
}
