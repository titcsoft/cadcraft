//! Co-editing: sessions joined by the bytes their links hand out, as the room server relays them.

use cadcraft_engine::Session;
use cadcraft_engine::collab::Link;
use serde_json::json;

struct Person {
    session: Session,
    link: Link,
    doc: u64,
    /// Updates others sent that this person has not received yet.
    inbox: Vec<Vec<u8>>,
}

impl Person {
    fn run(&mut self, id: &str, params: serde_json::Value) {
        self.session.execute(id, &params).unwrap_or_else(|e| panic!("{id} {params}: {e}"));
    }
    fn line(&mut self, x: f64, y: f64) {
        self.run("line", json!({"points": [[x, y], [x + 1.0, y + 1.0]]}));
    }
    fn len(&self) -> usize {
        self.session.docs.iter().find(|d| d.uid == self.doc).expect("open").doc.model.len()
    }
    fn select_all(&mut self) {
        let all: Vec<_> = self.session.state().expect("open").doc.model.handles();
        self.session.state_mut().expect("open").selection = all;
    }
    fn select_nth(&mut self, n: usize) -> bool {
        let st = self.session.state_mut().expect("open");
        let all = st.doc.model.handles();
        st.selection = if all.is_empty() { Vec::new() } else { vec![all[n % all.len()]] };
        !all.is_empty()
    }
}

struct Room(Vec<Person>);

impl Room {
    fn new(people: usize) -> Room {
        let mut session = Session::new();
        session.execute("circle", &json!({"center": [0, 0], "radius": 5})).expect("circle");
        session.execute("line", &json!({"points": [[0, 0], [10, 0]]})).expect("line");
        let link = Link::new();
        session.collab_seed(link.clone()).expect("seeds");
        let doc = session.state().expect("open").uid;
        let mut room = Room(vec![Person { session, link, doc, inbox: Vec::new() }]);
        let snapshot = room.0[0].link.snapshot().expect("snapshot");
        room.0[0].link.take_local();
        for _ in 1..people {
            let link = Link::new();
            link.import(&snapshot).expect("imports");
            let mut session = Session::empty();
            let i = session.collab_join(link.clone(), "Room").expect("joins");
            let doc = session.docs[i].uid;
            room.0.push(Person { session, link, doc, inbox: Vec::new() });
        }
        room
    }

    /// One frame of person `i`: what they did goes out, `take` of what waits for them comes in.
    fn frame(&mut self, i: usize, take: usize) {
        let p = &mut self.0[i];
        for update in p.inbox.drain(..take.min(p.inbox.len())) {
            p.link.import(&update).expect("imports");
        }
        p.session.collab_sync();
        assert_eq!(p.session.collab_stopped(p.doc), None);
        // What a command under way has drawn so far is not in the room.
        let check = if p.session.running.is_some() { None } else { p.session.collab_check(p.doc) };
        assert_eq!(check, None, "person {i} is not in step with the document");
        if let Some(update) = p.link.take_local() {
            for (j, other) in self.0.iter_mut().enumerate() {
                if j != i {
                    other.inbox.push(update.clone());
                }
            }
        }
    }

    fn settle(&mut self) {
        for _ in 0..2 {
            for i in 0..self.0.len() {
                self.frame(i, usize::MAX);
            }
        }
        let first = self.0[0].session.docs.iter().find(|d| d.uid == self.0[0].doc).expect("open").doc.clone();
        for p in &self.0[1..] {
            let other = &p.session.docs.iter().find(|d| d.uid == p.doc).expect("open").doc;
            assert_eq!(cadcraft_collab::difference(&first, other), None);
        }
    }
}

#[test]
fn a_joined_drawing_is_the_seeded_one_and_edits_reach_everyone() {
    let mut room = Room::new(3);
    room.settle();
    assert_eq!(room.0[2].len(), 2);
    room.0[1].line(3.0, 3.0);
    room.0[2].run("layer.new", json!({"name": "Walls"}));
    room.settle();
    assert!(room.0.iter().all(|p| p.len() == 3));
    assert!(room.0.iter().all(|p| p.session.state().expect("open").doc.layers.iter().any(|l| l.name == "Walls")));
}

#[test]
fn two_people_who_draw_at_once_never_share_a_handle() {
    let mut room = Room::new(2);
    for i in 0..5 {
        room.0[0].line(f64::from(i), 0.0);
        room.0[1].line(f64::from(i), 9.0);
    }
    room.settle();
    assert_eq!(room.0[0].len(), 12);
}

#[test]
fn moving_an_object_and_changing_its_layer_at_once_keeps_both() {
    let mut room = Room::new(2);
    room.0[1].run("layer.new", json!({"name": "Walls"}));
    room.settle();
    room.0[0].select_nth(0);
    room.0[0].run("move", json!({"from": [0, 0], "to": [7, 0]}));
    room.0[1].select_nth(0);
    room.0[1].run("properties.set", json!({"layer": "Walls"}));
    room.settle();
    let d = &room.0[0].session.state().expect("open").doc;
    let e = d.model.iter().next().expect("the circle");
    assert_eq!(e.common.layer, "Walls");
    assert!(matches!(&e.kind, cadcraft_doc::EntityKind::Circle(c) if c.center.x == 7.0), "{:?}", e.kind);
}

#[test]
fn undo_takes_back_only_your_own_work() {
    let mut room = Room::new(2);
    room.0[0].line(1.0, 1.0);
    room.settle();
    room.0[1].line(2.0, 2.0);
    room.settle();
    room.0[0].session.undo().expect("undoes").expect("a step");
    room.settle();
    assert_eq!(room.0[1].len(), 3, "the other person's line stays");
    room.0[0].session.redo().expect("redoes").expect("a step");
    room.settle();
    assert_eq!(room.0[1].len(), 4);
}

#[test]
fn undo_leaves_an_object_someone_else_changed_since() {
    let mut room = Room::new(2);
    room.0[0].select_nth(0);
    room.0[0].run("move", json!({"from": [0, 0], "to": [7, 0]}));
    room.settle();
    room.0[1].select_nth(0);
    room.0[1].run("move", json!({"from": [0, 0], "to": [0, 4]}));
    room.settle();
    room.0[0].session.undo().expect("undoes");
    room.settle();
    let d = &room.0[1].session.state().expect("open").doc;
    let e = d.model.iter().next().expect("the circle");
    assert!(matches!(&e.kind, cadcraft_doc::EntityKind::Circle(c) if (c.center.x, c.center.y) == (7.0, 4.0)), "{:?}", e.kind);
}

#[test]
fn a_reader_cannot_change_the_drawing() {
    let mut room = Room::new(2);
    let p = &mut room.0[1];
    p.session.collab_set_read_only(p.doc, true);
    assert!(p.session.execute("line", &json!({"points": [[0, 0], [1, 1]]})).is_err());
    assert!(p.session.start("line").is_err());
    room.0[0].line(5.0, 5.0);
    room.settle();
    assert_eq!(room.0[1].len(), 3);
}

#[test]
fn a_command_under_way_sends_nothing_until_it_ends_and_loses_nothing_that_arrives() {
    let mut room = Room::new(2);
    let p = &mut room.0[0].session;
    p.start("line").expect("starts");
    p.cmdline("0,0").expect("a point");
    p.cmdline("5,5").expect("a point");
    room.0[1].line(2.0, 2.0);
    room.frame(1, usize::MAX);
    room.frame(0, usize::MAX);
    assert_eq!(room.0[1].inbox.len(), 0);
    room.0[0].session.cancel();
    room.settle();
    room.0[0].session.undo().expect("undoes");
    room.settle();
    assert_eq!(room.0[1].len(), 3, "the seeded two and the other person's line");
}

/// A small generator, so that a failing seed can be run again.
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn act(p: &mut Person, rng: &mut Rng) {
    let (x, y) = (rng.next(50) as f64, rng.next(50) as f64);
    match rng.next(14) {
        0 | 1 => p.line(x, y),
        2 => p.run("circle", json!({"center": [x, y], "radius": 1.0 + rng.next(5) as f64})),
        3 => p.run("text", json!({"at": [x, y], "height": 2.5, "text": "Phòng khách"})),
        4 if p.select_nth(rng.next(100)) => p.run("erase", json!({})),
        5 if p.select_nth(rng.next(100)) => p.run("move", json!({"from": [0, 0], "to": [x, y]})),
        6 if p.select_nth(rng.next(100)) => p.run("copy", json!({"from": [0, 0], "to": [x, y]})),
        7 => {
            // Refused when there is one of that name.
            let _ = p.session.execute("layer.new", &json!({"name": format!("L{}", rng.next(6))}));
        }
        8 if p.select_nth(rng.next(100)) => {
            let _ = p.session.execute("properties.set", &json!({"layer": format!("L{}", rng.next(6))}));
        }
        9 if p.select_nth(rng.next(100)) => p.run("draworder", json!({"order": if rng.next(2) == 0 { "front" } else { "back" }})),
        10 | 11 => {
            let _ = p.session.undo().expect("undoes");
        }
        12 => {
            let _ = p.session.redo().expect("redoes");
        }
        13 if p.select_nth(rng.next(100)) => {
            let _ = p.session.execute("block", &json!({"name": format!("B{}", rng.next(4)), "base": [x, y]}));
        }
        _ => {}
    }
}

#[test]
fn people_who_do_anything_at_all_end_with_one_drawing() {
    let seeds = std::env::var("CADCRAFT_COLLAB_SEEDS").ok().and_then(|s| s.parse().ok()).unwrap_or(40u64);
    for seed in 1..=seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut room = Room::new(3);
        for _ in 0..60 {
            let i = rng.next(3);
            act(&mut room.0[i], &mut rng);
            if rng.next(3) > 0 {
                let take = rng.next(4);
                room.frame(i, take);
            }
        }
        let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| room.settle()));
        assert!(done.is_ok(), "seed {seed}");
        room.0[0].select_all();
    }
}
