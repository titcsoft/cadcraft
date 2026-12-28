//! Files into rooms and back.

use cadcraft_collab::Link;
use cadcraft_headless::{Error, Limits, export, import, isolated, media_refs, open, to_pdf};
use cadcraft_io::{SaveOptions, Version};

const APARTMENT: &[u8] = include_bytes!("../../../examples/apartment.dxf");

#[test]
fn a_dxf_goes_into_a_room_and_comes_back_whole() {
    let room = import(APARTMENT, &Limits::default()).expect("import");
    assert_eq!(media_refs(&room.snapshot).expect("refs"), [room.media[0].0.clone()]);
    let out = export(&room.snapshot, &room.media, &Limits::default()).expect("export");
    let before = cadcraft_io::read(APARTMENT, "a.dxf").expect("read");
    let after = cadcraft_io::read(&out, "a.dxf").expect("read back");
    // What a DXF does not hold exactly is not the room's doing.
    let before = cadcraft_io::read(&cadcraft_io::write(&before, "a.dxf").expect("write"), "a.dxf").expect("read back");
    assert!(before.model.len() > 50);
    assert_eq!(before.model.len(), after.model.len());
    assert_eq!(before.layers.len(), after.layers.len());
    assert_eq!(before.blocks.len(), after.blocks.len());
    assert!(before.model.iter().zip(after.model.iter()).all(|(a, b)| a.kind == b.kind && a.common.layer == b.common.layer));
}

#[test]
fn an_edit_made_in_the_room_is_in_the_exported_file() {
    let room = import(APARTMENT, &Limits::default()).expect("import");
    let link = Link::new();
    link.import(&room.snapshot).expect("import");
    let mut s = cadcraft_engine::Session::empty();
    s.collab_join(link.clone(), "Room").expect("join");
    s.execute("circle", &serde_json::json!({"center": [1234.0, 567.0], "radius": 89.0})).expect("circle");
    s.collab_sync();
    let out = export(&link.snapshot().expect("snapshot"), &room.media, &Limits::default()).expect("export");
    let after = cadcraft_io::read(&out, "a.dxf").expect("read back");
    let circles = after
        .model
        .iter()
        .filter(|e| matches!(&e.kind, cadcraft_doc::EntityKind::Circle(c) if (c.radius - 89.0).abs() < 1e-9 && (c.center.x - 1234.0).abs() < 1e-9))
        .count();
    assert_eq!(circles, 1);
}

/// The apartment as a DWG of `version`.
fn dwg(version: Version) -> Vec<u8> {
    let drawing = cadcraft_io::read(APARTMENT, "a.dxf").expect("read");
    let opts = SaveOptions { version: Some(version), ..SaveOptions::default() };
    cadcraft_io::write_with(&drawing, "a.dwg", &opts).expect("write a DWG")
}

#[test]
fn a_dwg_goes_into_a_room_and_comes_out_as_a_dwg_of_its_version() {
    isolated();
    let file = dwg(Version::R2013);
    let room = import(&file, &Limits::default()).expect("import");
    let out = export(&room.snapshot, &room.media, &Limits::default()).expect("export");
    assert_eq!(out[..6], file[..6]);
    let (before, after) = (cadcraft_io::read(&file, "a.dwg").expect("read"), cadcraft_io::read(&out, "a.dwg").expect("read back"));
    assert_eq!(after.model.len(), before.model.len());
    assert!(room.lost_on_save.is_empty(), "{:?}", room.lost_on_save);
}

#[test]
fn a_dwg_that_is_saved_as_a_newer_version_says_so_beforehand() {
    isolated();
    let room = import(&dwg(Version::R2000), &Limits::default()).expect("import");
    let out = export(&room.snapshot, &room.media, &Limits::default()).expect("export");
    assert_eq!(&out[..6], b"AC1018");
    assert!(room.lost_on_save.iter().any(|l| l.contains("written as a DWG of 2004")), "{:?}", room.lost_on_save);
}

/// How many pages a PDF has.
fn pages(pdf: &[u8]) -> usize {
    pdf.windows(9).filter(|w| w == b"/MediaBox").count()
}

#[test]
fn a_drawing_is_drawn_as_a_pdf_without_its_empty_layouts() {
    isolated();
    for file in [APARTMENT.to_vec(), dwg(Version::R2013)] {
        let drawing = cadcraft_io::read(&file, if file.starts_with(b"AC10") { "a.dwg" } else { "a.dxf" }).expect("read");
        let pdf = to_pdf(&file, &Limits::default()).expect("draw");
        assert!(pdf.starts_with(b"%PDF"));
        let empty = drawing.layouts.iter().filter(|l| l.entities.is_empty()).count();
        assert_eq!(pages(&pdf), 1 + drawing.layouts.len() - empty);
    }
    assert_eq!(to_pdf(b"%PDF-1.7", &Limits::default()).expect_err("not a drawing"), Error::UnknownFormat);
}

#[test]
fn what_is_not_a_drawing_or_too_large_is_refused() {
    assert_eq!(import(b"%PDF-1.7", &Limits::default()).err(), Some(Error::UnknownFormat));
    assert!(matches!(import(b"  0\nSECTION\n  2\nnonsense", &Limits::default()).err(), None | Some(Error::Read(_))));
    let small = Limits { max_objects: 3, ..Limits::default() };
    assert!(matches!(import(APARTMENT, &small).err(), Some(Error::TooBig(_))));
    let small = Limits { max_input: 3, ..Limits::default() };
    assert!(matches!(import(APARTMENT, &small).err(), Some(Error::TooBig(_))));
}

#[test]
fn an_export_without_its_base_is_an_error() {
    let room = import(APARTMENT, &Limits::default()).expect("import");
    assert_eq!(open(&room.snapshot, &[]).err(), Some(Error::MissingMedia(vec![room.media[0].0.clone()])));
}

#[test]
fn a_room_exports_the_same_file_each_time() {
    let room = import(APARTMENT, &Limits::default()).expect("import");
    let out = || export(&room.snapshot, &room.media, &Limits::default()).expect("export");
    assert!(out() == out());
}
