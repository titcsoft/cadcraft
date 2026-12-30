//! Co-editing: sessions joined by the bytes their links hand out, as the room server relays them.

use cadcraft_doc::EntityKind;
use cadcraft_engine::collab::Link;
use cadcraft_engine::{Accept, EngineError, Input, Interactive, Prompt, Session, Step};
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
    fn drawing(&self) -> &cadcraft_doc::Drawing {
        &self.session.docs.iter().find(|d| d.uid == self.doc).expect("open").doc
    }
    fn layouts(&self) -> Vec<(&str, usize)> {
        self.drawing().layouts.iter().map(|l| (l.name.as_str(), l.entities.len())).collect()
    }
    /// Objects on the layout `name`.
    fn on(&self, name: &str) -> Option<usize> {
        self.layouts().into_iter().find(|(n, _)| *n == name).map(|(_, len)| len)
    }
    /// Draws a line on the layout `name` and goes back to model space.
    fn line_on(&mut self, name: &str, x: f64) {
        self.run("layout.set", json!({"name": name}));
        self.line(x, 1.0);
        self.run("layout.set", json!({"name": "Model"}));
    }
    fn undo(&mut self) {
        self.session.undo().expect("undoes").expect("a step");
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
        Room::of(session, people)
    }

    /// `session` shares its drawing with `people - 1` others.
    fn of(mut session: Session, people: usize) -> Room {
        let link = Link::new();
        session.collab_seed(link.clone()).expect("seeds");
        let doc = session.state().expect("open").uid;
        let mut room = Room(vec![Person { session, link, doc, inbox: Vec::new() }]);
        for _ in 1..people {
            room.join(Session::empty());
        }
        room.0[0].link.take_local();
        room
    }

    /// One more person opens the drawing in `session`, before anybody else changed it.
    fn join(&mut self, mut session: Session) {
        let link = Link::new();
        link.import(&self.0[0].link.snapshot().expect("snapshot")).expect("imports");
        let i = session.collab_join(link.clone(), "Room").expect("joins");
        let doc = session.docs[i].uid;
        self.0.push(Person { session, link, doc, inbox: Vec::new() });
    }

    /// One frame of person `i`: what they did goes out, `take` of what waits for them comes in.
    /// Returns whether anything went out.
    fn frame(&mut self, i: usize, take: usize) -> bool {
        let p = &mut self.0[i];
        for update in p.inbox.drain(..take.min(p.inbox.len())) {
            p.link.import(&update).expect("imports");
        }
        p.session.collab_sync();
        assert_eq!(p.session.collab_stopped(p.doc), None);
        // What a command or routine under way has drawn so far is not in the room.
        let check = if p.session.running.is_some() || p.session.lisp_running() { None } else { p.session.collab_check(p.doc) };
        assert_eq!(check, None, "person {i} is not in step with the document");
        let Some(update) = p.link.take_local() else { return false };
        for (j, other) in self.0.iter_mut().enumerate() {
            if j != i {
                other.inbox.push(update.clone());
            }
        }
        true
    }

    fn settle(&mut self) {
        // Twice, and then until nobody writes: taking something in can make a person write.
        for round in 0.. {
            let mut wrote = false;
            for i in 0..self.0.len() {
                wrote |= self.frame(i, usize::MAX);
            }
            if round > 0 && !wrote {
                break;
            }
            assert!(round < 20, "people keep answering each other");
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
fn two_people_who_draw_after_an_audit_never_share_a_handle() {
    let mut room = Room::new(2);
    for p in &mut room.0 {
        p.line(3.0, 3.0);
    }
    room.settle();
    for p in &mut room.0 {
        p.run("audit", json!({"fix": true}));
    }
    for i in 0..5 {
        for p in &mut room.0 {
            p.line(f64::from(i), 9.0);
        }
    }
    room.settle();
    assert_eq!(room.0[0].len(), 14);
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
    assert!(matches!(&e.kind, EntityKind::Circle(c) if c.center.x == 7.0), "{:?}", e.kind);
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

/// Each way back a routine has: its own undo step, U in it, and U past its start.
#[test]
fn a_routine_that_waited_takes_back_only_your_own_work() {
    let line = "(command \"_.line\" \"1,1\" \"2,2\" \"\")";
    for (code, ran, undone) in [
        (format!("(progn {line} (getstring))"), 2, 1),
        (format!("(progn {line} {line} (getstring) (command \"_.u\"))"), 2, 1),
        (format!("(progn (command \"_.u\") {line} (getstring))"), 1, 0),
    ] {
        let mut room = Room::new(2);
        room.0[1].line(5.0, 5.0);
        room.settle();
        let start = room.0[1].len();
        room.0[1].session.lisp_eval(&code, false, false, Vec::new()).expect("starts");
        assert!(room.0[1].session.lisp_running(), "{code} waits");
        room.0[0].line(7.0, 7.0);
        room.frame(0, 0);
        room.frame(1, 1);
        room.0[1].session.cmdline("z").expect("answers");
        assert!(!room.0[1].session.lisp_running(), "{code} ends");
        room.settle();
        for p in &room.0 {
            assert_eq!(p.len(), start + ran, "{code}");
        }
        room.0[1].undo();
        room.settle();
        for p in &room.0 {
            assert_eq!(p.len(), start + undone, "{code}: the other person's line stays");
        }
    }
}

/// Where the lines of model space start.
fn starts(d: &cadcraft_doc::Drawing) -> Vec<(f64, f64)> {
    d.model.iter().filter_map(|e| if let EntityKind::Line(l) = &e.kind { Some((l.a.x, l.a.y)) } else { None }).collect()
}

/// The Undo option of a command that goes on after each of its edits.
#[test]
fn undo_inside_a_command_leaves_what_another_person_did_meanwhile() {
    // The command, what is typed until it waits after an edit, and what ends it after its U.
    let commands: [(&str, &[&str], &[&str]); 6] = [
        ("offset", &["2", "8,0", "8,1"], &[""]),
        ("trim", &["8,0"], &[""]),
        ("mocoro", &["8,0", "", "0,0", "M", "3,3"], &["X"]),
        ("fillet", &["R", "1", "M", "28,20", "20,28"], &[""]),
        ("chamfer", &["D", "1", "1", "M", "28,20", "20,28"], &[""]),
        ("pedit", &["M", "40,45", "", "W", "2"], &[""]),
    ];
    for (name, typed, end) in commands {
        let mut room = Room::new(2);
        room.0[0].run("line", json!({"points": [[20, 20], [30, 20]]}));
        room.0[0].run("line", json!({"points": [[20, 20], [20, 30]]}));
        room.0[0].run("pline", json!({"points": [[40, 40], [40, 50]]}));
        room.settle();
        let start = room.0[0].drawing().clone();
        let p = &mut room.0[0].session;
        p.set_selection(Vec::new());
        p.start(name).expect("starts");
        for word in typed {
            p.cmdline(word).unwrap_or_else(|e| panic!("{name} {word}: {e}"));
        }
        assert!(p.running.is_some(), "{name} waits");
        assert!(cadcraft_collab::difference(&start, room.0[0].drawing()).is_some(), "{name} edited");
        room.0[1].line(70.0, 70.0);
        room.0[1].select_nth(0);
        room.0[1].run("move", json!({"from": [0, 0], "to": [0, 100]}));
        room.frame(1, usize::MAX);
        room.frame(0, usize::MAX);
        for word in ["U"].iter().chain(end) {
            room.0[0].session.cmdline(word).unwrap_or_else(|e| panic!("{name} {word}: {e}"));
        }
        room.0[0].session.cancel();
        room.settle();
        for p in &room.0 {
            assert!(starts(p.drawing()).contains(&(70.0, 70.0)), "{name}: the line the other person drew stays");
            let moved = |e: &cadcraft_doc::Entity| matches!(&e.kind, EntityKind::Circle(c) if c.center.y == 100.0);
            assert!(p.drawing().model.iter().any(|e| moved(e)), "{name}: the circle stays where the other person moved it");
            assert_eq!(p.len(), start.model.len() + 1, "{name}: its own edit is undone");
        }
    }
}

/// The handles of the one who edits the array can be lower or higher than those of the other.
#[test]
fn closing_an_array_leaves_what_another_person_drew() {
    for save in [false, true] {
        for editor_is_lower in [false, true] {
            let mut room = Room::new(2);
            room.0.sort_by_key(|p| p.drawing().handseed);
            if !editor_is_lower {
                room.0.reverse();
            }
            room.0[1].line(60.0, 60.0);
            let circle = room.0[0].session.execute("circle", &json!({"center": [0, 40], "radius": 1})).expect("circle")["handle"].clone();
            let array = json!({"handles": [circle], "rows": 1, "cols": 3, "colSpacing": 4});
            let array = room.0[0].session.execute("arrayrect", &array).expect("array")["handle"].clone();
            room.settle();
            room.0[0].run("arrayedit", json!({"handle": array, "source": {}}));
            room.settle();
            room.0[1].line(70.0, 70.0);
            room.0[0].line(80.0, 80.0);
            room.settle();
            room.0[0].run("arrayclose", json!({"save": save}));
            room.settle();
            for p in &room.0 {
                assert_eq!(starts(p.drawing()), [(0.0, 0.0), (60.0, 60.0), (70.0, 70.0)], "save {save}, editor is lower: {editor_is_lower}");
            }
        }
    }
}

/// The array was opened before the drawing was shared, so its handles are lower than anybody's.
#[test]
fn closing_an_array_opened_before_sharing_leaves_what_others_drew() {
    for save in [false, true] {
        let mut session = Session::new();
        let circle = session.execute("circle", &json!({"center": [0, 40], "radius": 1})).expect("circle")["handle"].clone();
        let array = json!({"handles": [circle], "rows": 1, "cols": 3, "colSpacing": 4});
        let array = session.execute("arrayrect", &array).expect("array")["handle"].clone();
        session.execute("arrayedit", &json!({"handle": array, "source": {}})).expect("opens");
        let mut room = Room::of(session, 9);
        for p in &mut room.0[1..] {
            p.line(70.0, 70.0);
        }
        room.settle();
        room.0[0].run("arrayclose", json!({"save": save}));
        room.settle();
        for p in &room.0 {
            assert_eq!(starts(p.drawing()), [(70.0, 70.0); 8], "save {save}");
        }
    }
}

/// These commands keep the object they edit for their Undo, not the drawing.
#[test]
fn undo_inside_a_command_leaves_the_object_another_person_changed_meanwhile() {
    let commands: [(&str, usize, &[&str]); 4] = [
        ("lengthen", 1, &["DE", "2", "8,0"]),
        ("pedit", 2, &["40,45", "W", "2"]),
        ("textedit", 3, &["60,60", "other"]),
        ("splinedit", 4, &["80,80", "R"]),
    ];
    for (name, nth, typed) in commands {
        let mut room = Room::new(2);
        room.0[0].run("pline", json!({"points": [[40, 40], [40, 50]]}));
        room.0[0].run("text", json!({"at": [60, 60], "height": 2, "text": "one"}));
        room.0[0].run("spline", json!({"fit": [[80, 80], [90, 85], [100, 80]]}));
        room.settle();
        let low = |p: &Person| p.drawing().model.iter().nth(nth).map(|e| cadcraft_doc::entity_bounds(p.drawing(), e, 0).min.y);
        let start = room.0[0].drawing().clone();
        let p = &mut room.0[0].session;
        p.set_selection(Vec::new());
        p.start(name).expect("starts");
        for word in typed {
            p.cmdline(word).unwrap_or_else(|e| panic!("{name} {word}: {e}"));
        }
        assert!(p.running.is_some(), "{name} waits");
        assert!(cadcraft_collab::difference(&start, room.0[0].drawing()).is_some(), "{name} edited");
        room.0[1].select_nth(nth);
        room.0[1].run("move", json!({"from": [0, 0], "to": [0, 100]}));
        room.frame(1, usize::MAX);
        room.frame(0, usize::MAX);
        room.0[0].session.cmdline("U").unwrap_or_else(|e| panic!("{name} U: {e}"));
        room.0[0].session.cancel();
        room.settle();
        let there = low(&room.0[1]);
        assert!(there.is_some_and(|y| y > 90.0), "{name}: it stays where the other person moved it, at {there:?}");
        assert_eq!(low(&room.0[0]), there, "{name}");
    }
}

/// Decurve of PEDIT Multiple puts back the vertices from before Fit, which each step of Undo keeps too.
#[test]
fn decurve_after_undo_leaves_the_polyline_another_person_moved_meanwhile() {
    let mut room = Room::new(2);
    room.0[0].run("pline", json!({"points": [[40, 40], [40, 50], [50, 50]]}));
    room.settle();
    let p = &mut room.0[0].session;
    p.set_selection(Vec::new());
    p.start("pedit").expect("starts");
    for word in ["M", "40,45", "", "F", "W", "2"] {
        p.cmdline(word).expect("a word");
    }
    room.0[1].select_nth(2);
    room.0[1].run("move", json!({"from": [0, 0], "to": [0, 100]}));
    room.frame(1, usize::MAX);
    room.frame(0, usize::MAX);
    for word in ["U", "D"] {
        room.0[0].session.cmdline(word).expect("a word");
    }
    room.0[0].session.cancel();
    room.settle();
    for p in &room.0 {
        let line = p.drawing().model.iter().nth(2).expect("the polyline");
        assert!(cadcraft_doc::entity_bounds(p.drawing(), line, 0).min.y > 90.0);
    }
}

/// Undo in a command that waits would put the drawing it started in into the room.
#[test]
fn joining_a_room_ends_what_waits_in_another_drawing() {
    let mut room = Room::new(1);
    let mut session = Session::new();
    session.execute("line", &json!({"points": [[0, 0], [10, 0]]})).expect("line");
    session.start("offset").expect("starts");
    for word in ["2", "8,0", "8,1"] {
        session.cmdline(word).expect("a word");
    }
    room.join(session);
    assert!(room.0[1].session.running.is_none());
    room.settle();
    assert_eq!(room.0.iter().map(Person::len).collect::<Vec<_>>(), [2, 2]);
    assert_eq!(room.0[1].session.docs[0].doc.model.len(), 2, "the OFFSET stays in its own drawing");
}

#[test]
fn two_constraints_added_at_once_both_stay() {
    let mut room = Room::new(2);
    room.0[0].run("line", json!({"points": [[20, 20], [20, 30]]}));
    room.settle();
    let hex: Vec<String> = room.0[0].drawing().model.handles().iter().map(|h| h.hex()).collect();
    room.0[0].run("gchorizontal", json!({"h1": hex[1]}));
    room.0[1].run("gcvertical", json!({"h1": hex[2]}));
    room.settle();
    for p in &room.0 {
        assert_eq!(p.drawing().constraints.len(), 2);
    }
}

#[test]
fn dimensional_constraints_added_at_once_keep_their_own_size() {
    let mut room = Room::new(2);
    room.0[0].run("line", json!({"points": [[20, 20], [20, 35]]}));
    room.0[0].run("line", json!({"points": [[60, 20], [60, 35]]}));
    room.settle();
    let hex: Vec<String> = room.0[0].drawing().model.handles().iter().map(|h| h.hex()).collect();
    // The values, sorted, once each name was seen to stand for one of them.
    let sizes = |room: &Room| {
        let rows = cadcraft_constraints::parameter_table(room.0[0].drawing());
        let names: std::collections::HashSet<&str> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names.len(), rows.len(), "{rows:?}");
        let mut sizes: Vec<f64> = rows.iter().map(|r| r.value.expect("a value")).collect();
        sizes.sort_by(f64::total_cmp);
        sizes
    };
    room.0[0].run("dcaligned", json!({"h1": hex[1]}));
    room.0[1].run("dcaligned", json!({"h1": hex[2]}));
    room.0[1].run("dcaligned", json!({"h1": hex[3], "expr": "d1"}));
    room.settle();
    assert_eq!(sizes(&room), [10.0, 15.0, 15.0]);
    for (i, left) in [(0, [15.0, 15.0]), (1, [10.0, 15.0])] {
        room.0[i].undo();
        room.settle();
        assert_eq!(sizes(&room), left, "person {i} takes back their own");
        room.0[i].session.redo().expect("redoes");
        room.settle();
        assert_eq!(sizes(&room), [10.0, 15.0, 15.0]);
    }
}

#[test]
fn a_shared_name_leaves_every_size_alone_while_a_command_is_under_way() {
    let mut room = Room::new(2);
    room.0[0].run("line", json!({"points": [[20, 20], [20, 35]]}));
    room.settle();
    let hex: Vec<String> = room.0[0].drawing().model.handles().iter().map(|h| h.hex()).collect();
    room.0[0].run("dcaligned", json!({"h1": hex[1]}));
    room.0[1].run("dcaligned", json!({"h1": hex[2]}));
    let lengths = |p: &Person| -> Vec<f64> {
        let lines = p.drawing().model.iter().filter_map(|e| match &e.kind {
            EntityKind::Line(l) => Some((l.a - l.b).len()),
            _ => None,
        });
        lines.take(2).collect()
    };
    let p = &mut room.0[1].session;
    p.start("line").expect("starts");
    p.cmdline("50,50").expect("a point");
    room.frame(0, usize::MAX);
    room.frame(1, usize::MAX);
    let p = &mut room.0[1].session;
    p.cmdline("55,50").expect("a point");
    p.cmdline("").expect("ends");
    assert!(p.running.is_none());
    assert_eq!(lengths(&room.0[1]), [10.0, 15.0]);
    room.settle();
    room.0[0].line(70.0, 70.0);
    room.settle();
    for p in &room.0 {
        assert_eq!(lengths(p), [10.0, 15.0]);
        let mut names: Vec<&str> = p.drawing().constraints.iter().map(|c| c.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["d1", "d2"]);
    }
}

#[test]
fn a_parameter_keeps_to_the_constraint_it_was_written_for() {
    let mut room = Room::new(2);
    room.0[0].run("line", json!({"points": [[20, 20], [20, 35]]}));
    room.settle();
    let hex: Vec<String> = room.0[0].drawing().model.handles().iter().map(|h| h.hex()).collect();
    for (i, name) in [(0, "first"), (1, "second")] {
        room.0[i].run("dcaligned", json!({"h1": hex[i + 1]}));
        room.0[i].run("parameters", json!({"name": name, "expr": "d1*2"}));
    }
    room.settle();
    let values = |room: &Room| {
        let rows = cadcraft_constraints::parameter_table(room.0[0].drawing());
        ["first", "second"].map(|n| rows.iter().find(|r| r.name == n).and_then(|r| r.value))
    };
    assert_eq!(values(&room), [Some(20.0), Some(30.0)]);
    room.0[1].undo();
    room.settle();
    assert_eq!(values(&room), [Some(20.0), None]);
    room.0[1].session.redo().expect("redoes");
    room.settle();
    assert_eq!(values(&room), [Some(20.0), Some(30.0)]);
}

#[test]
fn parameters_and_parametric_settings_changed_at_once_all_stay() {
    let mut room = Room::new(2);
    room.0[0].run("parameters", json!({"name": "width", "expr": "4"}));
    room.0[1].run("parameters", json!({"name": "height", "expr": "7"}));
    room.0[0].run("setvar", json!({"name": "CONSTRAINTINFER", "value": 1}));
    room.0[1].run("constraintsettings", json!({"barTransparency": 20}));
    room.settle();
    for p in &room.0 {
        let parametric = &p.drawing().parametric;
        let mut names: Vec<&str> = parametric.parameters.iter().map(|q| q.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["height", "width"]);
        assert!(parametric.settings.infer);
        assert_eq!(parametric.settings.bar_transparency, 20);
    }
    room.0[0].run("setvar", json!({"name": "CONSTRAINTINFER", "value": 0}));
    room.0[1].run("constraintsettings", json!({"barTransparency": 30}));
    room.settle();
    for p in &room.0 {
        let settings = &p.drawing().parametric.settings;
        assert_eq!((settings.infer, settings.bar_transparency), (false, 30), "back at its default");
    }
}

#[test]
fn a_routine_that_changed_nothing_leaves_undo_and_redo_alone() {
    let mut room = Room::new(2);
    room.0[1].line(5.0, 5.0);
    room.0[1].undo();
    room.settle();
    room.0[1].session.lisp_eval("(getstring)", false, false, Vec::new()).expect("starts");
    room.0[0].line(7.0, 7.0);
    room.settle();
    let steps = |p: &Person| p.session.state().map(|st| (st.undo.len(), st.redo.len())).expect("open");
    let before = steps(&room.0[1]);
    room.0[1].session.cmdline("z").expect("answers");
    assert!(!room.0[1].session.lisp_running());
    assert_eq!(steps(&room.0[1]), before);
    room.0[1].session.redo().expect("redoes").expect("a step");
    room.settle();
    assert_eq!(room.0[0].len(), 4, "both lines are there");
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

/// A command whose next input fails inside.
struct Breaks;

impl Interactive for Breaks {
    fn name(&self) -> &'static str {
        "LINE"
    }
    fn prompt(&self, _: &Session) -> Prompt {
        Prompt::new("Next", Accept::TEXT)
    }
    fn input(&mut self, _: &mut Session, _: Input) -> Result<Step, EngineError> {
        Err(EngineError::Internal("line".into(), "broken".into()))
    }
}

#[test]
fn a_command_that_breaks_puts_back_your_drawing_and_keeps_what_arrived_meanwhile() {
    let mut room = Room::new(2);
    let p = &mut room.0[0].session;
    p.start("line").expect("starts");
    p.cmdline("0,0").expect("a point");
    p.cmdline("5,5").expect("a point");
    room.0[1].line(2.0, 2.0);
    room.frame(1, usize::MAX);
    room.frame(0, usize::MAX);
    let p = &mut room.0[0].session;
    p.running.as_mut().expect("runs").machine = Box::new(Breaks);
    p.input(Input::Text("x".into())).expect_err("breaks");
    assert!(p.running.is_none());
    room.settle();
    assert_eq!(room.0[1].len(), 3, "the seeded two and the other person's line");
}

/// A room of two where the first person has made the layout `Plan` with a line on it.
fn plan() -> Room {
    let mut room = Room::new(2);
    room.0[0].run("layout.new", json!({"name": "Plan"}));
    room.0[0].line_on("Plan", 0.0);
    room.settle();
    room
}

#[test]
fn renaming_a_layout_keeps_what_another_person_does_on_it() {
    let mut room = plan();
    let before = room.0[0].on("Plan").expect("a layout");
    room.0[0].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    room.0[1].line_on("Plan", 5.0);
    room.settle();
    assert_eq!(room.0[0].on("Sheet"), Some(before + 1));
    assert_eq!(room.0[0].on("Plan"), None);
    // The name is free again, and what is under it then is another layout.
    room.0[1].run("layout.new", json!({"name": "Plan"}));
    room.0[1].line_on("Plan", 1.0);
    room.0[0].line_on("Sheet", 7.0);
    room.settle();
    assert_eq!(room.0[1].on("Sheet"), Some(before + 2));
    room.0[1].run("layout.rename", json!({"from": "Sheet", "to": "SHEET"}));
    room.0[0].line_on("Sheet", 9.0);
    room.settle();
    assert_eq!(room.0[0].on("SHEET"), Some(before + 3));
}

#[test]
fn renaming_an_empty_layout_keeps_what_another_person_draws_on_it() {
    let mut room = Room::new(2);
    room.0[0].run("layout.new", json!({"name": "Plan"}));
    room.settle();
    let before = room.0[0].on("Plan").expect("a layout");
    room.0[0].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    room.0[1].line_on("Plan", 5.0);
    room.settle();
    assert_eq!(room.0[0].on("Sheet"), Some(before + 1));
}

#[test]
fn undo_and_redo_of_a_rename_keep_what_another_person_drew_since() {
    let mut room = plan();
    let before = room.0[0].on("Plan").expect("a layout");
    room.0[0].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    room.settle();
    room.0[1].line_on("Sheet", 5.0);
    room.settle();
    room.0[0].undo();
    room.settle();
    assert_eq!(room.0[1].on("Plan"), Some(before + 1), "{:?}", room.0[1].layouts());
    room.0[1].line_on("Plan", 6.0);
    room.settle();
    room.0[0].session.redo().expect("redoes").expect("a step");
    room.settle();
    assert_eq!(room.0[1].on("Sheet"), Some(before + 2), "{:?}", room.0[1].layouts());
}

#[test]
fn undo_after_another_person_renamed_the_layout_takes_back_only_your_own_work() {
    let mut room = plan();
    let before = room.0[0].on("Plan").expect("a layout");
    room.0[0].line_on("Plan", 5.0);
    room.settle();
    room.0[1].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    room.settle();
    room.0[0].undo();
    room.settle();
    assert_eq!(room.0[1].on("Sheet"), Some(before), "{:?}", room.0[1].layouts());
    assert_eq!(room.0[1].on("Plan"), None);
}

#[test]
fn a_layout_two_people_rename_at_once_stays_one_layout() {
    let mut room = plan();
    let (before, layouts) = (room.0[0].on("Plan").expect("a layout"), room.0[0].layouts().len());
    room.0[0].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    room.0[0].line_on("Sheet", 5.0);
    room.0[1].run("layout.rename", json!({"from": "Plan", "to": "Drawing"}));
    room.0[1].line_on("Drawing", 6.0);
    room.settle();
    assert_eq!(room.0[0].layouts().len(), layouts, "{:?}", room.0[0].layouts());
    let name = if room.0[0].on("Drawing").is_some() { "Drawing" } else { "Sheet" };
    assert_eq!(room.0[0].on(name), Some(before + 2));
    // The name that lost does not come back when the other one changes.
    room.0[1].run("layout.rename", json!({"from": name, "to": "Z"}));
    room.settle();
    assert_eq!((room.0[0].layouts().len(), room.0[0].on("Z")), (layouts, Some(before + 2)));
    room.0[0].run("layout.delete", json!({"name": "Z"}));
    room.settle();
    assert_eq!(room.0[1].layouts().len(), layouts - 1, "{:?}", room.0[1].layouts());
}

#[test]
fn undoing_a_new_layout_keeps_it_once_another_person_drew_on_it() {
    let mut room = Room::new(2);
    room.0[0].run("layout.new", json!({"name": "Plan"}));
    room.settle();
    let before = room.0[0].on("Plan").expect("a layout");
    room.0[1].line_on("Plan", 5.0);
    room.settle();
    room.0[0].undo();
    room.settle();
    assert_eq!(room.0[1].on("Plan"), Some(before + 1), "{:?}", room.0[1].layouts());
}

#[test]
fn two_people_who_make_a_layout_of_one_name_at_once_share_it() {
    let mut room = Room::new(2);
    for (p, x) in room.0.iter_mut().zip([0.0, 1.0]) {
        p.run("layout.new", json!({"name": "Plan", "viewport": false}));
        p.line_on("Plan", x);
    }
    room.settle();
    assert_eq!(room.0[0].on("Plan"), Some(2), "{:?}", room.0[0].layouts());
}

/// A room of two with a layout of each name, which holds that many objects.
fn layouts(names: &[(&str, usize)]) -> Room {
    let mut room = Room::new(2);
    for (name, objects) in names {
        make_layout(&mut room.0[0], name, *objects);
    }
    room.settle();
    room
}

fn make_layout(p: &mut Person, name: &str, objects: usize) {
    p.run("layout.new", json!({"name": name, "viewport": false}));
    for i in 0..objects {
        p.line_on(name, i as f64);
    }
}

/// How many objects each layout made for a test holds, in order, whatever its name.
fn sizes(p: &Person) -> Vec<usize> {
    let mut sizes: Vec<usize> = p.layouts().into_iter().map(|(_, n)| n).filter(|n| *n > 0).collect();
    sizes.sort_unstable();
    sizes
}

#[test]
fn layouts_that_get_one_name_at_once_all_stay() {
    // Both renamed.
    let mut room = layouts(&[("A", 3), ("B", 2)]);
    room.0[0].run("layout.rename", json!({"from": "A", "to": "X"}));
    room.0[1].run("layout.rename", json!({"from": "B", "to": "x"}));
    room.settle();
    assert_eq!(sizes(&room.0[1]), [2, 3], "{:?}", room.0[1].layouts());
    assert_eq!((room.0[1].on("X"), room.0[1].on("x (2)")), (Some(3), Some(2)));
    // The number goes with the reason for it, whatever else changed in between.
    room.0[1].line_on("x (2)", 9.0);
    room.0[1].run("layout.new", json!({"name": "C", "viewport": false}));
    room.settle();
    room.0[1].run("layout.delete", json!({"name": "C"}));
    room.settle();
    room.0[0].run("layout.rename", json!({"from": "X", "to": "Y"}));
    room.settle();
    assert_eq!((room.0[0].on("Y"), room.0[0].on("x")), (Some(3), Some(3)), "{:?}", room.0[0].layouts());
    // One renamed and one made.
    for renamer in 0..2 {
        let mut room = layouts(&[("A", 3)]);
        room.0[renamer].run("layout.rename", json!({"from": "A", "to": "X"}));
        make_layout(&mut room.0[1 - renamer], "X", 2);
        room.settle();
        assert_eq!(sizes(&room.0[1]), [2, 3], "{:?}", room.0[1].layouts());
    }
}

#[test]
fn undoing_a_rename_leaves_the_layout_that_has_the_old_name_now() {
    let mut room = layouts(&[("Plan", 3)]);
    room.0[0].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    room.settle();
    make_layout(&mut room.0[1], "Plan", 2);
    room.settle();
    room.0[0].undo();
    room.settle();
    for p in &room.0 {
        assert_eq!((p.on("Plan"), p.on("Sheet")), (Some(2), Some(3)), "{:?}", p.layouts());
    }
    // The same when the other one is this person's own, and someone else drew in it.
    let mut room = layouts(&[("Plan", 3)]);
    room.0[0].run("layout.rename", json!({"from": "Plan", "to": "Sheet"}));
    make_layout(&mut room.0[0], "Plan", 0);
    room.settle();
    room.0[1].line_on("Plan", 1.0);
    room.settle();
    room.0[0].undo();
    room.0[0].undo();
    room.settle();
    for p in &room.0 {
        assert_eq!((p.on("Plan"), p.on("Sheet")), (Some(1), Some(3)), "{:?}", p.layouts());
    }
}

/// Makes the block `name` of that many new lines, which leaves an insert of it.
fn make_block(p: &mut Person, name: &str, lines: usize) {
    for i in 0..lines {
        p.line(i as f64, 20.0);
    }
    let st = p.session.state_mut().expect("open");
    let all = st.doc.model.handles();
    st.selection = all[all.len() - lines..].to_vec();
    p.run("block", json!({"name": name, "base": [0, 0]}));
}

/// How many objects each insert shows, in the order of the inserts.
fn shows(p: &Person) -> Vec<usize> {
    let d = p.drawing();
    let mut shows: Vec<(cadcraft_doc::Handle, usize)> = Vec::new();
    for e in d.model.iter() {
        if let cadcraft_doc::EntityKind::Insert(i) = &e.kind {
            shows.push((e.handle, d.block(&i.block).map_or(0, |b| b.entities.len())));
        }
    }
    shows.sort_unstable();
    shows.into_iter().map(|(_, n)| n).collect()
}

#[test]
fn blocks_that_get_one_name_at_once_all_stay_and_inserts_show_their_own() {
    // Both renamed.
    let mut room = Room::new(2);
    make_block(&mut room.0[0], "A", 3);
    make_block(&mut room.0[0], "B", 2);
    room.settle();
    assert_eq!(shows(&room.0[1]), [3, 2]);
    room.0[0].run("rename", json!({"table": "block", "from": "A", "to": "X"}));
    room.0[1].run("rename", json!({"table": "block", "from": "B", "to": "X"}));
    room.settle();
    for p in &room.0 {
        assert_eq!(shows(p), [3, 2]);
        assert_eq!(p.drawing().block("X (2)").map(|b| b.entities.len()), Some(2));
    }
    // The number goes with the reason for it.
    room.0[0].run("rename", json!({"table": "block", "from": "X", "to": "Y"}));
    room.settle();
    assert_eq!(shows(&room.0[1]), [3, 2]);
    assert_eq!(room.0[0].drawing().block("X").map(|b| b.entities.len()), Some(2));
    for _ in 0..2 {
        room.0[0].undo();
        room.settle();
        assert_eq!((shows(&room.0[0]), shows(&room.0[1])), (vec![3, 2], vec![3, 2]));
    }
    // One renamed and one made.
    let mut room = Room::new(2);
    make_block(&mut room.0[0], "A", 3);
    room.settle();
    room.0[0].run("rename", json!({"table": "block", "from": "A", "to": "X"}));
    make_block(&mut room.0[1], "X", 2);
    room.settle();
    let mut all = shows(&room.0[0]);
    all.sort_unstable();
    assert_eq!(all, [2, 3]);
}

/// Names a command gives by counting.
#[test]
fn what_two_people_make_without_a_name_at_once_stays_two() {
    let mut room = Room::new(2);
    room.settle();
    for (i, (cols, radius)) in [(2, 1.0), (5, 3.0)].into_iter().enumerate() {
        let p = &mut room.0[i];
        let circle = p.session.execute("circle", &json!({"center": [0, 40 * (i + 1)], "radius": radius})).expect("circle")["handle"].clone();
        p.run("arrayrect", json!({"handles": [circle], "rows": 1, "cols": cols, "colSpacing": 9}));
        p.select_nth(i);
        let h = p.session.state().expect("open").selection[0].hex();
        p.run("group", json!({"handles": [h]}));
        for n in 0..=i {
            p.select_nth(n);
            p.run("copyclip", json!({}));
        }
        p.run("pasteblock", json!({"at": [20 * i, 90]}));
    }
    room.settle();
    for p in &room.0 {
        let d = p.drawing();
        let mut arrays: Vec<_> = d
            .blocks
            .values()
            .filter_map(|b| {
                let source = d.block(&b.array.as_ref()?.source)?;
                let radii: Vec<_> =
                    source.entities.iter().filter_map(|e| if let EntityKind::Circle(c) = &e.kind { Some(c.radius) } else { None }).collect();
                Some((b.entities.len(), radii))
            })
            .collect();
        arrays.sort_by_key(|(items, _)| *items);
        assert_eq!(arrays, [(2, vec![1.0]), (5, vec![3.0])]);
        assert_eq!(d.groups.len(), 2, "{:?}", d.groups);
        let pasted: Vec<_> = d.blocks.values().filter(|b| b.name.starts_with("A$C")).map(|b| b.entities.len()).collect();
        assert_eq!(pasted, [1, 1]);
    }
}

#[test]
fn a_dimension_keeps_its_own_picture_when_two_blocks_get_one_name() {
    let mut room = Room::new(2);
    for (name, lines, y) in [("A", 3, 5), ("B", 2, 9)] {
        make_block(&mut room.0[0], name, lines);
        room.0[0].run("dimlinear", json!({"p1": [0, 0], "p2": [9, 0], "at": [0, y]}));
        let d = room.0[0].session.doc_mut().expect("open");
        let h = d.model.last().expect("the dimension").handle;
        assert!(d.model.modify(h, |e| if let EntityKind::Dimension(m) = &mut e.kind {
            m.block = Some(name.into())
        }));
    }
    room.settle();
    room.0[0].run("rename", json!({"table": "block", "from": "A", "to": "Y"}));
    room.0[1].run("rename", json!({"table": "block", "from": "B", "to": "Y"}));
    room.settle();
    for p in &room.0 {
        let d = p.drawing();
        let block = |e: &cadcraft_doc::Entity| if let EntityKind::Dimension(m) = &e.kind { m.block.clone() } else { None };
        let pictures: Vec<_> = d.model.iter().filter_map(|e| d.block(&block(e)?).map(|b| b.entities.len())).collect();
        assert_eq!(pictures, [3, 2]);
    }
}

#[test]
fn undoing_a_rename_leaves_the_block_that_has_the_old_name_now() {
    let mut room = Room::new(2);
    make_block(&mut room.0[0], "A", 3);
    room.settle();
    room.0[0].run("rename", json!({"table": "block", "from": "A", "to": "X"}));
    room.settle();
    make_block(&mut room.0[1], "A", 2);
    room.settle();
    let before = shows(&room.0[0]);
    room.0[0].undo();
    room.settle();
    for p in &room.0 {
        assert_eq!(shows(p), before);
        assert_eq!((p.drawing().block("A").map(|b| b.entities.len()), p.drawing().block("X").map(|b| b.entities.len())), (Some(2), Some(3)));
    }
    room.0[0].undo();
    room.settle();
    assert_eq!(room.0[1].drawing().block("A").map(|b| b.entities.len()), Some(2));
}

#[test]
fn undoing_one_of_two_renames_made_at_once_makes_no_third_block_or_layout() {
    // Which rename the room takes depends on ids drawn at random.
    for _ in 0..12 {
        let mut room = Room::new(2);
        for (name, n) in [("A", 3), ("B", 2)] {
            make_block(&mut room.0[0], name, n);
            make_layout(&mut room.0[0], name, n);
        }
        room.settle();
        let start = shows(&room.0[0]);
        let rename = |p: &mut Person, from: &str, to: &str| {
            p.run("rename", json!({"table": "block", "from": from, "to": to}));
            p.run("layout.rename", json!({"from": from, "to": to}));
        };
        rename(&mut room.0[0], "A", "X");
        rename(&mut room.0[1], "B", "X");
        rename(&mut room.0[1], "A", "Y");
        room.settle();
        for who in [1, 1, 0, 1] {
            room.0[who].undo();
            room.settle();
            for p in &room.0 {
                assert_eq!(sizes(p), [2, 3], "{:?}", p.layouts());
                assert_eq!(p.drawing().blocks.keys().filter(|k| !k.starts_with('*')).count(), 2, "{:?}", p.drawing().blocks.keys());
                assert_eq!(shows(p), start);
            }
        }
    }
}

#[test]
fn undoing_one_of_two_renames_a_script_made_makes_no_third_block() {
    for _ in 0..12 {
        let mut room = Room::new(2);
        for (name, n) in [("A", 3), ("B", 2)] {
            make_block(&mut room.0[0], name, n);
        }
        room.settle();
        let start = shows(&room.0[0]);
        room.0[0].run("rename", json!({"table": "block", "from": "A", "to": "X"}));
        let rename = |from: &str, to: &str| format!("(command \"_.-rename\" \"block\" \"{from}\" \"{to}\")\n");
        room.0[1].run("script", json!({"text": rename("B", "X") + &rename("A", "Y")}));
        assert!(room.0[1].drawing().block("Y").is_some(), "the script ran");
        // Both are written before either hears of the other.
        for who in 0..2 {
            room.frame(who, 0);
        }
        room.settle();
        room.0[1].undo();
        room.settle();
        for p in &room.0 {
            assert_eq!(p.drawing().blocks.keys().filter(|k| !k.starts_with('*')).count(), 2, "{:?}", p.drawing().blocks.keys());
            assert_eq!(shows(p), start);
        }
    }
}

#[test]
fn a_person_stays_on_their_layout_when_its_name_goes_to_another() {
    let mut room = layouts(&[("A", 3), ("B", 2)]);
    for (who, name) in [(0, "A"), (1, "B")] {
        room.0[who].run("layout.rename", json!({"from": name, "to": "X"}));
        room.0[who].run("layout.set", json!({"name": "X"}));
    }
    room.settle();
    for (p, size) in room.0.iter().zip([3, 2]) {
        let cadcraft_doc::Space::Paper(name) = &p.session.state().unwrap().space else { panic!("on the Model tab") };
        assert_eq!(p.on(name), Some(size), "{name}");
    }
}

#[test]
fn a_person_stays_on_the_layout_another_person_made_when_they_undo() {
    let mut room = Room::new(2);
    room.0[0].line(1.0, 1.0);
    room.settle();
    make_layout(&mut room.0[1], "Theirs", 1);
    room.settle();
    room.0[0].run("layout.set", json!({"name": "Theirs"}));
    room.0[0].line(2.0, 2.0);
    let shown = |room: &Room| room.0[0].session.state().expect("open").space.clone();
    for _ in 0..2 {
        room.0[0].undo();
        assert_eq!(shown(&room), cadcraft_doc::Space::Paper("Theirs".into()));
        room.settle();
    }
    room.0[1].run("layout.rename", json!({"from": "Theirs", "to": "Ours"}));
    room.settle();
    assert_eq!(shown(&room), cadcraft_doc::Space::Paper("Ours".into()));
}

/// Makes the block `Door` of the first object, which leaves an insert of it.
fn door(p: &mut Person) {
    p.select_nth(0);
    p.run("block", json!({"name": "Door", "base": [0, 0]}));
}

fn missing(d: &cadcraft_doc::Drawing) -> Vec<String> {
    let mut out = Vec::new();
    for e in d.model.iter().chain(d.layouts.iter().flat_map(|l| l.entities.iter())).chain(d.blocks.values().flat_map(|b| b.entities.iter())) {
        if d.layer(&e.common.layer).is_none() {
            out.push(format!("layer {}", e.common.layer));
        }
        if let cadcraft_doc::EntityKind::Insert(i) = &e.kind
            && d.block(&i.block).is_none()
        {
            out.push(format!("block {}", i.block));
        }
    }
    out
}

#[test]
fn undoing_a_new_block_keeps_it_once_another_person_used_it() {
    let mut room = Room::new(2);
    door(&mut room.0[0]);
    room.settle();
    room.0[1].run("insert", json!({"name": "Door", "at": [9, 9]}));
    room.settle();
    room.0[0].undo();
    room.settle();
    let d = room.0[1].drawing();
    assert_eq!(missing(d), Vec::<String>::new());
    assert_eq!(d.block("Door").map(|b| b.entities.len()), Some(1));
}

#[test]
fn redoing_an_insert_brings_back_the_block_another_person_deleted_meanwhile() {
    let mut room = Room::new(2);
    door(&mut room.0[0]);
    room.settle();
    room.0[1].run("insert", json!({"name": "Door", "at": [9, 9]}));
    room.settle();
    room.0[1].undo();
    room.settle();
    room.0[0].undo();
    room.settle();
    assert!(room.0[1].drawing().block("Door").is_none(), "nothing names it");
    room.0[1].session.redo().expect("redoes").expect("a step");
    room.settle();
    let d = room.0[0].drawing();
    assert_eq!(missing(d), Vec::<String>::new());
    assert_eq!(d.block("Door").map(|b| b.entities.len()), Some(1));
}

#[test]
fn a_renamed_block_that_is_used_while_its_maker_takes_it_back_stays() {
    let mut room = Room::new(2);
    door(&mut room.0[0]);
    room.0[0].run("rename", json!({"table": "block", "from": "Door", "to": "Gate"}));
    room.settle();
    room.0[1].run("insert", json!({"name": "Gate", "at": [9, 9]}));
    room.0[0].undo();
    room.0[0].undo();
    room.settle();
    for p in &room.0 {
        assert_eq!(missing(p.drawing()), Vec::<String>::new());
        assert_eq!(shows(p), [1]);
    }
}

#[test]
fn a_block_inside_one_that_nobody_inserts_stays() {
    let mut room = Room::new(2);
    make_block(&mut room.0[0], "Leaf", 2);
    room.settle();
    // One makes a block of the other's insert, and takes the insert of that away again.
    let p = &mut room.0[1];
    let insert = p.drawing().model.last().expect("an insert").handle;
    p.session.state_mut().expect("open").selection = vec![insert];
    p.run("block", json!({"name": "Door", "base": [0, 0]}));
    let last = p.drawing().model.last().expect("an insert").handle;
    p.session.state_mut().expect("open").selection = vec![last];
    p.run("erase", json!({}));
    room.0[0].undo();
    room.settle();
    for p in &room.0 {
        assert_eq!(missing(p.drawing()), Vec::<String>::new());
        assert_eq!(p.drawing().block("Leaf").map(|b| b.entities.len()), Some(2));
    }
}

#[test]
fn a_block_that_comes_back_when_its_name_is_taken_gets_another() {
    let mut room = Room::new(2);
    door(&mut room.0[0]);
    room.settle();
    room.0[0].run("rename", json!({"table": "block", "from": "Door", "to": "Gate"}));
    room.settle();
    room.0[1].run("insert", json!({"name": "Gate", "at": [9, 9]}));
    for _ in 0..2 {
        room.0[0].undo();
        room.frame(0, 0);
    }
    make_block(&mut room.0[0], "Gate", 3);
    room.settle();
    for p in &room.0 {
        assert_eq!(missing(p.drawing()), Vec::<String>::new());
        let mut shows = shows(p);
        shows.sort_unstable();
        assert_eq!(shows, [1, 3], "{:?}", p.drawing().blocks.keys().collect::<Vec<_>>());
    }
}

#[test]
fn renaming_a_block_another_person_inserts_at_once_keeps_the_insert() {
    let mut room = Room::new(2);
    door(&mut room.0[0]);
    room.settle();
    room.0[0].run("rename", json!({"table": "block", "from": "Door", "to": "Gate"}));
    room.0[1].run("insert", json!({"name": "Door", "at": [9, 9]}));
    room.settle();
    let d = room.0[0].drawing();
    assert_eq!(missing(d), Vec::<String>::new());
    assert_eq!(d.blocks.values().filter(|b| b.name == "Door" || b.name == "Gate").count(), 1);
    // And the insert follows the name back when the rename is undone.
    room.0[0].undo();
    room.settle();
    assert_eq!(missing(room.0[1].drawing()), Vec::<String>::new());
}

#[test]
fn a_layer_goes_only_when_nobody_uses_it() {
    let put = |p: &mut Person| {
        p.select_nth(0);
        p.run("properties.set", json!({"layer": "Walls"}));
    };
    // Its maker takes it back after another person used it.
    let mut room = Room::new(2);
    room.0[0].run("layer.new", json!({"name": "Walls"}));
    room.settle();
    put(&mut room.0[1]);
    room.settle();
    room.0[0].undo();
    room.settle();
    assert_eq!(missing(room.0[1].drawing()), Vec::<String>::new());
    // Or while they do.
    let mut room = Room::new(2);
    room.0[0].run("layer.new", json!({"name": "Walls"}));
    room.settle();
    put(&mut room.0[1]);
    room.0[0].undo();
    room.settle();
    assert_eq!(missing(room.0[1].drawing()), Vec::<String>::new());
    // One that nobody uses goes.
    let mut room = Room::new(2);
    room.0[0].run("layer.new", json!({"name": "Walls"}));
    room.settle();
    room.0[0].undo();
    room.settle();
    assert!(room.0[1].drawing().layer("Walls").is_none());
}

#[test]
fn what_another_person_draws_under_or_over_goes_there_in_your_undo_steps_too() {
    let mut room = Room::new(2);
    for i in 0..5 {
        room.0[0].line(f64::from(i), 0.0);
    }
    room.settle();
    let first = room.0[1].drawing().model.handles()[0];
    room.0[1].line(9.0, 9.0);
    let new = room.0[1].drawing().model.last().expect("a line").handle;
    room.0[1].session.state_mut().expect("open").selection = vec![new];
    room.0[1].run("draworder", json!({"order": "back"}));
    room.settle();
    for _ in 0..3 {
        room.0[0].undo();
        room.settle();
        assert_eq!(room.0[1].drawing().model.handles()[..2], [new, first]);
    }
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
    match rng.next(20) {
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
        // Any of these is refused when the name is taken or gone.
        14 => {
            let _ = p.session.execute("layout.new", &json!({"name": format!("P{}", rng.next(4))}));
        }
        15 => {
            let _ = p.session.execute("layout.rename", &json!({"from": format!("P{}", rng.next(4)), "to": format!("P{}", rng.next(4))}));
        }
        16 if rng.next(3) == 0 => {
            let _ = p.session.execute("layout.delete", &json!({"name": format!("P{}", rng.next(4))}));
        }
        16 | 17 => {
            let name = format!("P{}", rng.next(4));
            if p.on(&name).is_some() {
                p.line_on(&name, x);
            }
        }
        18 => {
            let _ = p.session.execute("rename", &json!({"table": "block", "from": format!("B{}", rng.next(4)), "to": format!("B{}", rng.next(4))}));
        }
        19 => {
            let _ = p.session.execute("insert", &json!({"name": format!("B{}", rng.next(4)), "at": [x, y]}));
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
        assert_eq!(missing(room.0[0].drawing()), Vec::<String>::new(), "seed {seed}");
        room.0[0].select_all();
    }
}
