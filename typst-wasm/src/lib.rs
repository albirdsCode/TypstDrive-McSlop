use base64::prelude::{Engine as _, BASE64_STANDARD};
use chrono::Datelike;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use typst::diag::{FileError, FileResult, Warned};
use typst::format::Complete;
use typst::foundations::{Bytes, Datetime, Duration};
use typst::introspection::PagedPosition;
use typst::layout::{Abs, Point};
use typst::model::Document;
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::{Library, LibraryExt, World, WorldExt};
use typst_ide::{IdeWorld, Jump};
use typst_layout::PagedDocument;
use typst_svg::{SvgFormat, SvgOptions};
use wasm_bindgen::prelude::*;

mod speaker_notes;

#[derive(Deserialize)]
struct CompileInput {
    entrypoint: String,
    files: HashMap<String, String>,
    #[serde(default)]
    packages: HashMap<String, HashMap<String, String>>,
    #[serde(default)]
    today: Option<(i32, u32, u32)>,
    #[serde(default)]
    now: Option<i64>,
    #[serde(default)]
    editable_paths: Vec<String>,
}

#[derive(Serialize)]
struct Diagnostic {
    message: String,
    severity: String,
    from: Option<usize>,
    to: Option<usize>,
}

#[derive(Serialize)]
struct Stats {
    pages: usize,
    words: usize,
    characters: usize,
    characters_excluding_spaces: usize,
}

#[derive(Serialize)]
struct CompileOutput {
    svgs: Option<Vec<String>>,
    errors: Option<Vec<Diagnostic>>,
    stats: Option<Stats>,
    page_hashes: Option<Vec<String>>,
    notes: Option<Vec<Option<speaker_notes::Note>>>,
}

#[derive(Serialize)]
struct PagePoint {
    page: usize,
    x: f64,
    y: f64,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum ClickTarget {
    Source { path: String, offset: usize },
    Page(PagePoint),
}

fn library() -> &'static typst::utils::LazyHash<Library> {
    static LIBRARY: OnceLock<typst::utils::LazyHash<Library>> = OnceLock::new();
    LIBRARY
        .get_or_init(|| typst::utils::LazyHash::new(Library::builder([typst_svg::FORMAT]).build()))
}

struct Fonts {
    fonts: Vec<Font>,
}

fn embedded_fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let fonts: Vec<Font> = typst_kit::fonts::embedded().map(|(font, _)| font).collect();
        Fonts { fonts }
    })
}

struct BrowserWorld {
    main: FileId,
    files: HashMap<String, Bytes>,
    packages: HashMap<String, HashMap<String, Bytes>>,
    book: typst::utils::LazyHash<FontBook>,
    fonts: Vec<Font>,
    today: Option<(i32, u32, u32)>,
    now: Option<i64>,
    editable_paths: HashSet<String>,
}

struct SessionState {
    world: BrowserWorld,
    document: Option<PagedDocument>,
    svgs: HashMap<u128, String>,
}

thread_local! {
    static SESSION: RefCell<Option<SessionState>> = const { RefCell::new(None) };
}

#[derive(Deserialize)]
struct TextChanges(HashMap<String, String>);

fn apply_text_changes(world: &mut BrowserWorld, changes: TextChanges) {
    for path in &world.editable_paths {
        world.files.remove(path);
    }
    world
        .editable_paths
        .extend(changes.0.keys().map(|path| normalize(path)));
    for (path, text) in changes.0 {
        world
            .files
            .insert(normalize(&path), Bytes::new(text.into_bytes()));
    }
}

fn diagnostics(
    world: &BrowserWorld,
    errors: typst::diag::EcoVec<typst::diag::SourceDiagnostic>,
) -> String {
    serde_json::to_string(
        &errors
            .into_iter()
            .map(|error| {
                let range = world.range(error.span);
                Diagnostic {
                    message: error.message.to_string(),
                    severity: format!("{:?}", error.severity),
                    from: range.as_ref().map(|r| r.start),
                    to: range.as_ref().map(|r| r.end),
                }
            })
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string())
}

fn compile_world(world: &BrowserWorld) -> Result<PagedDocument, String> {
    let Warned {
        output,
        warnings: _,
    } = typst::compile::<PagedDocument>(world);
    output.map_err(|errors| diagnostics(world, errors))
}

fn normalize(path: &str) -> String {
    path.trim_start_matches('/').replace('\\', "/")
}

fn file_id(path: &str) -> Option<FileId> {
    VirtualPath::new(path)
        .ok()
        .map(|path| FileId::new(RootedPath::new(VirtualRoot::Project, path)))
}

fn project_path(id: FileId) -> Option<String> {
    matches!(id.root(), VirtualRoot::Project).then(|| normalize(id.vpath().get_without_slash()))
}

fn decode_files(files: HashMap<String, String>) -> Result<HashMap<String, Bytes>, String> {
    files
        .into_iter()
        .map(|(name, value)| {
            BASE64_STANDARD
                .decode(value)
                .map(Bytes::new)
                .map(|data| (normalize(&name), data))
                .map_err(|_| format!("Invalid file data for {name}"))
        })
        .collect()
}

impl BrowserWorld {
    fn new(input: CompileInput) -> Result<Self, String> {
        let files = decode_files(input.files)?;
        let packages = input
            .packages
            .into_iter()
            .map(|(name, files)| decode_files(files).map(|files| (name, files)))
            .collect::<Result<_, _>>()?;
        let mut fonts = embedded_fonts().fonts.clone();
        for (name, data) in &files {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".ttf") || lower.ends_with(".otf") || lower.ends_with(".ttc") {
                fonts.extend(Font::iter(data.clone()));
            }
        }
        let book = FontBook::from_infos(fonts.iter().map(|font| font.info().clone()));
        let main = file_id(&input.entrypoint).ok_or_else(|| "Invalid entrypoint".to_string())?;
        Ok(Self {
            main,
            files,
            packages,
            book: typst::utils::LazyHash::new(book),
            fonts,
            today: input.today,
            now: input.now,
            editable_paths: input
                .editable_paths
                .into_iter()
                .map(|path| normalize(&path))
                .collect(),
        })
    }

    fn load(&self, id: FileId) -> FileResult<Bytes> {
        let path = normalize(id.vpath().get_without_slash());
        if let VirtualRoot::Package(package) = id.root() {
            let key = if package.namespace.as_str() == "typstdrive" {
                format!("{}:{}", package.name, package.version)
            } else {
                format!(
                    "@{}/{}:{}",
                    package.namespace, package.name, package.version
                )
            };
            return self
                .packages
                .get(&key)
                .and_then(|files| files.get(&path))
                .cloned()
                .ok_or_else(|| FileError::NotFound(path.into()));
        }
        self.files
            .get(&path)
            .cloned()
            .ok_or_else(|| FileError::NotFound(path.into()))
    }
}

impl IdeWorld for BrowserWorld {
    fn upcast(&self) -> &dyn World {
        self
    }
}

impl World for BrowserWorld {
    fn library(&self) -> &typst::utils::LazyHash<Library> {
        library()
    }
    fn book(&self) -> &typst::utils::LazyHash<FontBook> {
        &self.book
    }
    fn main(&self) -> FileId {
        self.main
    }
    fn source(&self, id: FileId) -> FileResult<Source> {
        let data = self.load(id)?;
        let text = std::str::from_utf8(&data).map_err(|_| FileError::InvalidUtf8)?;
        Ok(Source::new(id, text.to_owned()))
    }
    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.load(id)
    }
    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.get(index).cloned()
    }
    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        let (year, month, day) = match offset {
            Some(value) => {
                let seconds = self.now? + value.hours() as i64 * 3600;
                let date = chrono::DateTime::from_timestamp(seconds, 0)?.date_naive();
                (date.year(), date.month(), date.day())
            }
            None => self.today?,
        };
        Datetime::from_ymd(year, month as u8, day as u8)
    }
}

impl BrowserWorld {
    pub(crate) fn with_main(&self, path: &str, text: String) -> OverlayWorld<'_> {
        let main = file_id(path).unwrap_or_else(|| file_id("main.typ").unwrap());
        OverlayWorld {
            base: self,
            main: Source::new(main, text),
        }
    }
}

pub(crate) struct OverlayWorld<'a> {
    base: &'a BrowserWorld,
    main: Source,
}

impl World for OverlayWorld<'_> {
    fn library(&self) -> &typst::utils::LazyHash<Library> {
        self.base.library()
    }
    fn book(&self) -> &typst::utils::LazyHash<FontBook> {
        self.base.book()
    }
    fn main(&self) -> FileId {
        self.main.id()
    }
    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main.id() {
            Ok(self.main.clone())
        } else {
            self.base.source(id)
        }
    }
    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.base.file(id)
    }
    fn font(&self, index: usize) -> Option<Font> {
        self.base.font(index)
    }
    fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
        self.base.today(offset)
    }
}

fn compile_document(input: &str) -> Result<(BrowserWorld, PagedDocument), String> {
    let parsed: CompileInput = serde_json::from_str(input).map_err(|error| error.to_string())?;
    let world = BrowserWorld::new(parsed)?;
    let document = compile_world(&world)?;
    Ok((world, document))
}

fn svg_options(document: &PagedDocument) -> SvgOptions<Complete> {
    let requested = SvgOptions::default();
    requested.resolve(document.options().get::<SvgFormat>())
}

fn text_stats(document: &PagedDocument) -> Stats {
    fn append(frame: &typst::layout::Frame, text: &mut String) {
        for (_, item) in frame.items() {
            match item {
                typst::layout::FrameItem::Text(item) => {
                    text.push_str(&item.text);
                    text.push(' ');
                }
                typst::layout::FrameItem::Group(group) => append(&group.frame, text),
                _ => {}
            }
        }
    }
    let mut text = String::new();
    for page in document.pages() {
        append(&page.frame, &mut text);
    }
    Stats {
        pages: document.pages().len(),
        words: text.split_whitespace().count(),
        characters: text.chars().count(),
        characters_excluding_spaces: text.chars().filter(|c| !c.is_whitespace()).count(),
    }
}

fn hash(svg: &str) -> String {
    Sha256::digest(svg.as_bytes())
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn compile_output(
    world: &BrowserWorld,
    document: &PagedDocument,
    previous: Option<&HashMap<u128, String>>,
) -> (String, HashMap<u128, String>) {
    let options = svg_options(document);
    let mut cached = HashMap::with_capacity(document.pages().len());
    let svgs: Vec<String> = document
        .pages()
        .iter()
        .map(|page| {
            let key = typst::utils::hash128(page);
            let svg = previous
                .and_then(|svgs| svgs.get(&key))
                .cloned()
                .unwrap_or_else(|| typst_svg::svg(page, &options));
            cached.insert(key, svg.clone());
            svg
        })
        .collect();
    let page_hashes = svgs.iter().map(|svg| hash(svg)).collect();
    let notes = speaker_notes::page_notes(world, document);
    let output = serde_json::to_string(&CompileOutput {
        svgs: Some(svgs),
        errors: None,
        stats: Some(text_stats(document)),
        page_hashes: Some(page_hashes),
        notes,
    })
    .unwrap();
    (output, cached)
}

fn compile_error(error: String) -> String {
    if error.starts_with('[') {
        format!(r#"{{"svgs":null,"errors":{error},"stats":null,"page_hashes":null}}"#)
    } else {
        serde_json::to_string(&CompileOutput {
            svgs: None,
            errors: Some(vec![Diagnostic {
                message: error,
                severity: "Error".into(),
                from: None,
                to: None,
            }]),
            stats: None,
            page_hashes: None,
            notes: None,
        })
        .unwrap()
    }
}

#[wasm_bindgen]
pub fn initialize_session(input: &str) -> Result<(), JsValue> {
    let parsed: CompileInput =
        serde_json::from_str(input).map_err(|error| JsValue::from_str(&error.to_string()))?;
    let world = BrowserWorld::new(parsed).map_err(|error| JsValue::from_str(&error))?;
    SESSION.with(|session| {
        *session.borrow_mut() = Some(SessionState {
            world,
            document: None,
            svgs: HashMap::new(),
        })
    });
    Ok(())
}

#[wasm_bindgen]
pub fn compile_session(changes: &str) -> String {
    let changes = match serde_json::from_str::<TextChanges>(changes) {
        Ok(changes) => changes,
        Err(error) => return compile_error(error.to_string()),
    };
    SESSION.with(|session| {
        let mut session = session.borrow_mut();
        let Some(state) = session.as_mut() else {
            return compile_error("Browser compiler session is not initialized".into());
        };
        apply_text_changes(&mut state.world, changes);
        match compile_world(&state.world) {
            Ok(document) => {
                let (output, svgs) = compile_output(&state.world, &document, Some(&state.svgs));
                state.document = Some(document);
                state.svgs = svgs;
                output
            }
            Err(error) => {
                state.document = None;
                compile_error(error)
            }
        }
    })
}

#[wasm_bindgen]
pub fn compile_svg(input: &str) -> String {
    match compile_document(input) {
        Ok((world, document)) => compile_output(&world, &document, None).0,
        Err(error) => compile_error(error),
    }
}

fn point(document: &PagedDocument, position: &PagedPosition) -> Option<PagePoint> {
    let size = document.pages().get(position.page.get() - 1)?.frame.size();
    if size.x <= Abs::zero() || size.y <= Abs::zero() {
        return None;
    }
    Some(PagePoint {
        page: position.page.get(),
        x: position.point.x / size.x,
        y: position.point.y / size.y,
    })
}

fn cursor_in_document(
    world: &BrowserWorld,
    document: &PagedDocument,
    path: &str,
    utf16_offset: usize,
) -> Vec<PagePoint> {
    let Some(source) = file_id(path).and_then(|id| world.source(id).ok()) else {
        return Vec::new();
    };
    let Some(cursor) = source.lines().utf16_to_byte(utf16_offset) else {
        return Vec::new();
    };
    typst_ide::jump_from_cursor(document, &source, cursor)
        .iter()
        .filter_map(|position| point(document, position))
        .collect()
}

#[wasm_bindgen]
pub fn session_cursor_positions(path: &str, utf16_offset: usize) -> String {
    let output = SESSION.with(|session| {
        let session = session.borrow();
        let Some(state) = session.as_ref() else {
            return Vec::new();
        };
        let Some(document) = state.document.as_ref() else {
            return Vec::new();
        };
        cursor_in_document(&state.world, document, path, utf16_offset)
    });
    serde_json::to_string(&output).unwrap()
}

#[wasm_bindgen]
pub fn cursor_positions(input: &str, path: &str, utf16_offset: usize) -> String {
    let output = compile_document(input)
        .ok()
        .map(|(world, document)| cursor_in_document(&world, &document, path, utf16_offset))
        .unwrap_or_default();
    serde_json::to_string(&output).unwrap()
}

fn target_in_document(
    world: &BrowserWorld,
    document: &PagedDocument,
    page: usize,
    x: f64,
    y: f64,
) -> Option<ClickTarget> {
    let size = document.pages().get(page.checked_sub(1)?)?.frame.size();
    let position = PagedPosition {
        page: std::num::NonZeroUsize::new(page)?,
        point: Point::new(size.x * x.clamp(0.0, 1.0), size.y * y.clamp(0.0, 1.0)),
    };
    match typst_ide::jump_from_click(world, document, &position)? {
        Jump::File(id, byte) => {
            let path = project_path(id)?;
            let offset = world.source(id).ok()?.lines().byte_to_utf16(byte)?;
            Some(ClickTarget::Source { path, offset })
        }
        Jump::Position(position) => point(document, &position).map(ClickTarget::Page),
        Jump::Url(_) => None,
    }
}

#[wasm_bindgen]
pub fn session_click_target(page: usize, x: f64, y: f64) -> String {
    let target = SESSION.with(|session| {
        let session = session.borrow();
        let state = session.as_ref()?;
        target_in_document(&state.world, state.document.as_ref()?, page, x, y)
    });
    serde_json::to_string(&target).unwrap()
}

#[wasm_bindgen]
pub fn click_target(input: &str, page: usize, x: f64, y: f64) -> String {
    let target = compile_document(input)
        .ok()
        .and_then(|(world, document)| target_in_document(&world, &document, page, x, y));
    serde_json::to_string(&target).unwrap()
}

#[wasm_bindgen]
pub fn evict_cache() {
    typst::comemo::evict(0);
}
