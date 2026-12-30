//! CADCraft with no window, for a server that seeds co-editing rooms from drawing files and
//! exports them.
//!
//! [`import`] opens a DXF or DWG as File > Open does and writes it into an empty room exactly as a
//! person's seed does. Before the snapshot is returned it is read back and compared with the
//! drawing that was written (the gate): a drawing the room would hold differently is refused.
//!
//! [`export`] reads a room's snapshot as a person joining does and writes a file of the type the
//! room came from, a DXF or a DWG. [`Imported::lost_on_save`] says beforehand what that file lacks.
//!
//! [`to_pdf`] draws a file with no room, for a server's previews.
//!
//! A room holds what CADCraft can edit. What it keeps of a file only to write it back (other
//! programs' objects, dictionaries, page setup records) is not in it, so the room names the file
//! it came from by its SHA-256 (the room's *base*). [`import`] hands that file back for the server
//! to store, [`media_refs`] names it, and [`export`] needs its bytes to put those parts back.
//!
//! Each call is bounded: the input size and the object count are capped, and the call runs under a
//! deadline. A deadline can only abandon a call that does not return, not stop it, so the caller
//! should still run each call in a process of its own with a memory limit, as collab-server does.
//! That process must also say so ([`isolated`]) before it reads or writes a file.
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::fmt::Write as _;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use cadcraft_collab::{Link, Replica, difference};
use cadcraft_doc::{Drawing, EntityKind, Space};
use cadcraft_io::pdf::{MAX_PAGES, PdfOptions, pdf_sheets};
use cadcraft_io::{SaveOptions, Version};
use sha2::Digest as _;

pub const SCHEMA: u32 = cadcraft_collab::SCHEMA;

/// Files a room refers to, by SHA-256 in hex.
pub type Media = Vec<(String, Arc<Vec<u8>>)>;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most bytes of file or snapshot a call accepts.
    pub max_input: usize,
    /// The most objects, in every space and block, a drawing may hold.
    pub max_objects: usize,
    pub deadline: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_input: 64 << 20, max_objects: 500_000, deadline: Duration::from_secs(90) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    UnknownFormat,
    Read(String),
    TooBig(String),
    Timeout(Duration),
    Room(String),
    /// The room would hold the drawing otherwise than the file does: where they first differ.
    Gate(String),
    MissingMedia(Vec<String>),
    Write(String),
    Panic,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::UnknownFormat => write!(f, "not a drawing file (.dxf or .dwg)"),
            Error::Read(e) => write!(f, "could not read the file: {e}"),
            Error::TooBig(e) => write!(f, "the drawing is too large: {e}"),
            Error::Timeout(d) => write!(f, "gave up after {d:?}"),
            Error::Room(e) => write!(f, "{e}"),
            Error::Gate(d) => write!(f, "a room would not hold this drawing as the file does ({d})"),
            Error::MissingMedia(h) => write!(f, "the store lacks {} file(s) the room refers to: {}", h.len(), h.join(", ")),
            Error::Write(e) => write!(f, "could not write the file: {e}"),
            Error::Panic => write!(f, "internal error"),
        }
    }
}

impl std::error::Error for Error {}

pub struct Imported {
    pub snapshot: Vec<u8>,
    pub schema: u32,
    /// The file itself, which the room names as its base.
    pub media: Media,
    /// What people in the room don't see of the file.
    pub left_out: Vec<String>,
    /// What the file held that a file written from the room lacks.
    pub lost_on_save: Vec<String>,
}

/// Says that this process exists only to run one of these calls and is contained by its parent, so
/// the DWG reader and writer may run in it. Without this a DWG is refused. From here on the process
/// also uses only the fonts it was built with, so it reads no file of the machine it runs on.
pub fn isolated() {
    cadcraft_io::dwg_worker::allow_in_process();
    cadcraft_fonts::ttf::use_compiled_in_only();
}

fn sha256(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes).iter().fold(String::with_capacity(64), |mut hex, b| {
        let _ = write!(hex, "{b:02x}");
        hex
    })
}

fn bounded<T: Send + 'static>(limits: &Limits, work: impl FnOnce() -> Result<T, Error> + Send + 'static) -> Result<T, Error> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("cadcraft-headless".into())
        .stack_size(64 << 20)
        .spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or(Err(Error::Panic));
            let _ = tx.send(result);
        })
        .map_err(|e| Error::Room(format!("starting a worker: {e}")))?;
    rx.recv_timeout(limits.deadline).unwrap_or(Err(Error::Timeout(limits.deadline)))
}

fn too_big(bytes: &[u8], limits: &Limits) -> Result<(), Error> {
    if bytes.len() > limits.max_input {
        return Err(Error::TooBig(format!("{} bytes, more than {}", bytes.len(), limits.max_input)));
    }
    Ok(())
}

fn check_size(d: &Drawing, limits: &Limits) -> Result<(), Error> {
    let layouts = d.layouts.iter().map(|l| l.entities.len());
    let blocks = d.blocks.values().map(|b| b.entities.len());
    let objects = d.model.len() + layouts.chain(blocks).sum::<usize>();
    if objects > limits.max_objects {
        return Err(Error::TooBig(format!("{objects} objects, more than {}", limits.max_objects)));
    }
    Ok(())
}

const DXF: &str = "room.dxf";
const DWG: &str = "room.dwg";

/// The name to read or write `file` under, by what it holds.
fn sniff(file: &[u8]) -> Option<&'static str> {
    if file.starts_with(b"AC10") {
        return Some(DWG);
    }
    if file.starts_with(b"AutoCAD Binary DXF") {
        return Some(DXF);
    }
    // An ASCII DXF is lines of group codes and values, the first code 0 (a section) or 999 (a
    // comment).
    let head = file.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(file);
    let line = head.split(|b| *b == b'\n').next().unwrap_or_default().trim_ascii();
    matches!(line, b"0" | b"999").then_some(DXF)
}

/// The version a DWG says it is of; `None` for one older than CADCraft writes.
fn version_of(dwg: &[u8]) -> Option<Version> {
    std::str::from_utf8(dwg.get(..6)?).ok().and_then(Version::parse)
}

/// What `file`, a DWG, loses when `d`, read from it, is written again.
fn lost_in_dwg(file: &[u8], d: &Drawing) -> Result<Vec<String>, Error> {
    let (written, left_out) = cadcraft_io::write_noted(d, DWG, &SaveOptions::default()).map_err(|e| Error::Write(e.to_string()))?;
    let mut lost: Vec<String> = left_out.iter().map(|(kind, count)| format!("{count} {kind}: a DWG is written without them")).collect();
    let version = version_of(&written).unwrap_or_default();
    lost.extend(cadcraft_io::dwg_notes(d, version));
    if version < Version::R2007 {
        let spaces = std::iter::once(&d.model).chain(d.layouts.iter().map(|l| &l.entities)).chain(d.blocks.values().map(|b| &b.entities));
        let leaders = spaces.flat_map(|s| s.iter()).filter(|e| matches!(e.kind, EntityKind::MLeader(_))).count();
        if leaders > 0 {
            lost.push(format!("{leaders} multileaders: a DWG older than 2007 holds them as leaders with text"));
        }
    }
    if version_of(file) != Some(version) {
        lost.push(format!("the file's version: it is written as a DWG of {}", version.year()));
    }
    Ok(lost)
}

fn read(file: &[u8]) -> Result<Drawing, Error> {
    let name = sniff(file).ok_or(Error::UnknownFormat)?;
    cadcraft_io::read(file, name).map_err(|e| Error::Read(e.to_string()))
}

fn room(e: cadcraft_collab::Error) -> Error {
    Error::Room(e.to_string())
}

fn join(snapshot: &[u8]) -> Result<(Arc<Drawing>, Link), Error> {
    let link = Link::reader();
    link.import(snapshot).map_err(room)?;
    let (_, drawing) = Replica::join(link.clone()).map_err(room)?;
    Ok((drawing, link))
}

/// Draws a DXF or DWG file as a PDF: the model fitted to a page, then each layout on its own
/// paper, without the ones that have nothing on them.
pub fn to_pdf(file: &[u8], limits: &Limits) -> Result<Vec<u8>, Error> {
    too_big(file, limits)?;
    let (file, limits) = (file.to_vec(), *limits);
    bounded(&limits, move || {
        let drawing = read(&file)?;
        check_size(&drawing, &limits)?;
        let mut layouts: Vec<_> = drawing.layouts.iter().collect();
        layouts.sort_by_key(|l| l.tab_order);
        let sheets = layouts.into_iter().map(|l| (Space::Paper(l.name.clone()), &l.entities));
        let mut spaces: Vec<Space> = std::iter::once((Space::Model, &drawing.model))
            .chain(sheets)
            .filter(|(space, entities)| entities.iter().any(|e| !Drawing::is_sheet_viewport(space, e)))
            .map(|(space, _)| space)
            .take(MAX_PAGES)
            .collect();
        if spaces.is_empty() {
            spaces.push(Space::Model);
        }
        pdf_sheets(&drawing, &spaces, &PdfOptions { compress: true, ..PdfOptions::default() }).map_err(|e| Error::Write(e.to_string()))
    })
}

/// Writes a DXF or DWG file (told apart by its bytes) into a new room.
pub fn import(file: &[u8], limits: &Limits) -> Result<Imported, Error> {
    too_big(file, limits)?;
    let (file, limits) = (file.to_vec(), *limits);
    bounded(&limits, move || {
        let mut drawing = Arc::new(read(&file)?);
        check_size(&drawing, &limits)?;
        let mut left_out = cadcraft_collab::left_out(&drawing);
        left_out.extend(drawing.read_notes.iter().cloned());
        let mut lost_on_save = drawing.read_notes.clone();
        if sniff(&file) == Some(DWG) {
            lost_on_save.extend(lost_in_dwg(&file, &drawing)?);
        }
        let link = Link::new();
        Replica::seed(link.clone(), &mut drawing).map_err(room)?;
        let hash = sha256(&file);
        link.set_base(&hash).map_err(room)?;
        let snapshot = link.snapshot().map_err(room)?;
        let (back, _) = join(&snapshot)?;
        if let Some(d) = difference(&drawing, &back) {
            return Err(Error::Gate(d));
        }
        Ok(Imported { snapshot, schema: SCHEMA, media: vec![(hash, Arc::new(file))], left_out, lost_on_save })
    })
}

/// The hashes of the files a snapshot refers to.
pub fn media_refs(snapshot: &[u8]) -> Result<Vec<String>, Error> {
    let link = Link::new();
    link.import(snapshot).map_err(room)?;
    Ok(link.base().into_iter().collect())
}

/// Reads a room's snapshot into a drawing, with the parts of its base the room does not hold.
pub fn open(snapshot: &[u8], media: &[(String, Arc<Vec<u8>>)]) -> Result<Drawing, Error> {
    let (drawing, link) = join(snapshot)?;
    let mut drawing = Arc::unwrap_or_clone(drawing);
    if let Some(hash) = link.base() {
        let Some((_, bytes)) = media.iter().find(|(h, _)| *h == hash) else {
            return Err(Error::MissingMedia(vec![hash]));
        };
        let base = read(bytes)?;
        drawing.foreign = base.foreign;
        drawing.file_page_setups = base.file_page_setups;
        drawing.rasters = base.rasters;
    }
    Ok(drawing)
}

/// Writes a room's snapshot as a file of its base's type. Every hash the room refers to must be in
/// `media`.
pub fn export(snapshot: &[u8], media: &[(String, Arc<Vec<u8>>)], limits: &Limits) -> Result<Vec<u8>, Error> {
    too_big(snapshot, limits)?;
    let (snapshot, media, limits) = (snapshot.to_vec(), media.to_vec(), *limits);
    bounded(&limits, move || {
        let drawing = open(&snapshot, &media)?;
        check_size(&drawing, &limits)?;
        let base = media_refs(&snapshot)?;
        let base = media.iter().find(|(hash, _)| base.contains(hash));
        let name = base.and_then(|(_, file)| sniff(file)).unwrap_or(DXF);
        cadcraft_io::write(&drawing, name).map_err(|e| Error::Write(e.to_string()))
    })
}
