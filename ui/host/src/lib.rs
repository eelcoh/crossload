//! Host adapter implementing `crossload_ui::Commands` over crossload's existing read-only
//! [`Library`] and [`history::Record`].
//!
//! Safety boundaries enforced here:
//! - Read-only: PR 1 never writes, deletes, or mutates books or devices (discovery reads only,
//!   without persisting the cache or touching import/card/kobo).
//! - Opaque IDs: books are identified to the punk UI by opaque IDs (`b0`, `b1`, ...); no raw
//!   filesystem paths are used as command authority.
//! - Bounded replies: `catalog.page` and `history.read` stop adding entries before 48 KiB, safely
//!   under `punk-tui`'s 64 KiB reply limit.

use std::sync::Mutex;

use ambit_caps::Clock;
use crossload::books::{Book, Library, Place, Scan, Snapshot};
use crossload::cache;
use crossload::history;
use crossload_ui::{Commands, WithCommands};
use punk_tui::Cancel;
use serde::{Deserialize, Serialize};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_REPLY_BYTES: usize = 48 * 1024;
const MAX_PAGE_ITEMS: usize = 25;
const MAX_HISTORY_ENTRIES: usize = 200;
const PLACES: [Place; 3] = [Place::Local, Place::Kobo, Place::CrossPoint];

#[derive(Debug, Default)]
struct State {
    generation: u64,
    snapshot: Snapshot,
    books: Vec<BookDto>,
}

/// Implements `crossload_ui::Commands` backed by a real or simulated [`Library`].
pub struct CatalogHost {
    library: Library,
    state: Mutex<State>,
}

impl CatalogHost {
    pub fn new(library: Library) -> Self {
        Self {
            library,
            state: Mutex::new(State::default()),
        }
    }

    fn scan_library(&self, cancel: &Cancel) -> Result<Snapshot, String> {
        let mut scan = Scan::new();
        let index = cache::Index::open(None, self.library.clock.clone());
        for place in PLACES {
            if cancel.cancelled() {
                return Err("cancelled".to_string());
            }
            let listing = match self.library.list(place, &index) {
                Ok(listing) => listing,
                Err(err) => {
                    scan.finished(place, Err(format!("{err:#}")));
                    continue;
                }
            };
            let todo = scan.listed(place, listing);
            for item in todo {
                if cancel.cancelled() {
                    return Err("cancelled".to_string());
                }
                let book = self.library.read(place, item, &index);
                scan.book(place, book);
            }
            scan.finished(place, Ok(()));
        }
        Ok(scan.snapshot())
    }
}

impl Commands for CatalogHost {
    fn catalog_refresh(&self, _arg: &str, cancel: &Cancel) -> Result<String, String> {
        let snapshot = self.scan_library(cancel)?;
        let places = place_statuses(&snapshot);
        let books: Vec<BookDto> = snapshot
            .books
            .iter()
            .enumerate()
            .map(|(i, book)| to_book_dto(i, book, &self.library))
            .collect();
        let total = books.len();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.generation += 1;
        let generation = state.generation;
        state.snapshot = snapshot;
        state.books = books;
        serde_json::to_string(&RefreshReply {
            generation,
            total,
            places,
        })
        .map_err(|e| e.to_string())
    }

    fn catalog_page(&self, arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let req: PageRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let places = place_statuses(&state.snapshot);
        if req.generation != state.generation {
            return serde_json::to_string(&PageReply {
                generation: req.generation,
                more: false,
                places,
                books: Vec::new(),
            })
            .map_err(|e| e.to_string());
        }
        let start = req.from.min(state.books.len());
        let mut books = Vec::new();
        for item in state.books[start..].iter().take(MAX_PAGE_ITEMS) {
            books.push(item.clone());
            let candidate = PageReply {
                generation: state.generation,
                more: start + books.len() < state.books.len(),
                places: places.clone(),
                books: books.clone(),
            };
            let len = serde_json::to_vec(&candidate)
                .map_err(|e| e.to_string())?
                .len();
            if len > MAX_REPLY_BYTES && books.len() > 1 {
                books.pop();
                break;
            }
        }
        let more = start + books.len() < state.books.len();
        serde_json::to_string(&PageReply {
            generation: state.generation,
            more,
            places,
            books,
        })
        .map_err(|e| e.to_string())
    }

    fn history_read(&self, _arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let raw = history::read(self.library.history.as_ref(), MAX_HISTORY_ENTRIES);
        let mut entries = Vec::new();
        for item in raw.into_iter().rev() {
            entries.push(HistoryDto {
                stamp: shorten(&history::stamp(item.at), 24),
                title: shorten(&item.title, 40),
                to: shorten(item.to.label(), 24),
                ok: item.ok,
                detail: shorten(&item.detail, 40),
            });
            let len = serde_json::to_vec(&HistoryReply {
                entries: entries.clone(),
            })
            .map_err(|e| e.to_string())?
            .len();
            if len > MAX_REPLY_BYTES {
                entries.pop();
                break;
            }
        }
        serde_json::to_string(&HistoryReply { entries }).map_err(|e| e.to_string())
    }
}

/// Builds the punk-lang crossload catalog app wired to `library` and `clock`.
pub fn init(library: Library, clock: impl Clock) -> punk_tui::App {
    crossload_ui::init(clock).with_commands(CatalogHost::new(library))
}

#[derive(Debug, Deserialize)]
struct PageRequest {
    generation: u64,
    from: usize,
}

#[derive(Clone, Debug, Serialize)]
struct PlaceInfoDto {
    state: &'static str,
    count: usize,
    unreadable: usize,
    detail: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaceStatusesDto {
    local: PlaceInfoDto,
    kobo: PlaceInfoDto,
    cross_point: PlaceInfoDto,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BookDto {
    id: String,
    title: String,
    author: String,
    series: String,
    series_key: String,
    kind: String,
    detail: String,
    local: &'static str,
    kobo: &'static str,
    cross_point: &'static str,
    unreadable: bool,
    optimized: bool,
    preferred_place: String,
    preferred_format: String,
    path_label: String,
}

#[derive(Debug, Serialize)]
struct RefreshReply {
    generation: u64,
    total: usize,
    places: PlaceStatusesDto,
}

#[derive(Debug, Serialize)]
struct PageReply {
    generation: u64,
    more: bool,
    places: PlaceStatusesDto,
    books: Vec<BookDto>,
}

#[derive(Clone, Debug, Serialize)]
struct HistoryDto {
    stamp: String,
    title: String,
    to: String,
    ok: bool,
    detail: String,
}

#[derive(Debug, Serialize)]
struct HistoryReply {
    entries: Vec<HistoryDto>,
}

fn place_statuses(snapshot: &Snapshot) -> PlaceStatusesDto {
    PlaceStatusesDto {
        local: place_info(snapshot, Place::Local),
        kobo: place_info(snapshot, Place::Kobo),
        cross_point: place_info(snapshot, Place::CrossPoint),
    }
}

fn place_info(snapshot: &Snapshot, place: Place) -> PlaceInfoDto {
    let status = snapshot
        .status
        .iter()
        .find(|(p, _)| *p == place)
        .map(|(_, s)| s.as_str())
        .unwrap_or("Checking");
    if status.starts_with("Ready") {
        let count = snapshot.books.iter().filter(|b| b.has(place)).count();
        let unreadable = snapshot
            .books
            .iter()
            .filter(|b| {
                b.copies
                    .iter()
                    .any(|c| c.place == place && c.sha.is_empty())
            })
            .count();
        return PlaceInfoDto {
            state: "ready",
            count,
            unreadable,
            detail: String::new(),
        };
    }
    if status.starts_with("Checking") {
        return PlaceInfoDto {
            state: "checking",
            count: 0,
            unreadable: 0,
            detail: String::new(),
        };
    }
    let reason = status.strip_prefix("Unavailable: ").unwrap_or(status);
    if reason == "Not configured" {
        PlaceInfoDto {
            state: "unconfigured",
            count: 0,
            unreadable: 0,
            detail: String::new(),
        }
    } else {
        PlaceInfoDto {
            state: "unavailable",
            count: 0,
            unreadable: 0,
            detail: shorten(reason, 28),
        }
    }
}

fn to_book_dto(index: usize, book: &Book, library: &Library) -> BookDto {
    let preferred = book.preferred();
    let finite_index = book.series_index.filter(|idx| idx.is_finite());
    let series_base = book.series.as_deref().map(|name| shorten(name, 60));
    let series = match (&series_base, finite_index) {
        (Some(name), Some(idx)) if idx.fract() == 0.0 => {
            shorten(&format!("{name} #{}", idx as i64), 72)
        }
        (Some(name), Some(idx)) => shorten(&format!("{name} #{idx}"), 72),
        (Some(name), None) => shorten(name, 72),
        (None, _) => String::new(),
    };
    let series_key = match (&series_base, finite_index) {
        (Some(name), idx) => format!(
            "0{}\u{1}{:09.3}",
            shorten(&name.to_lowercase(), 60),
            idx.unwrap_or(0.0).clamp(-999_999.0, 999_999.0)
        ),
        (None, _) => "1".to_string(),
    };
    let unreadable = !book.copies.is_empty() && book.copies.iter().all(|c| c.sha.is_empty());
    let detail = preferred
        .map(|c| shorten(&format_size(c.size), 24))
        .unwrap_or_default();
    BookDto {
        id: format!("b{index}"),
        title: shorten(&book.title, 80),
        author: shorten(&book.author, 60),
        series,
        series_key,
        kind: preferred
            .map(|c| shorten(c.format.label(), 16))
            .unwrap_or_default(),
        detail,
        local: copy_state(book, Place::Local),
        kobo: copy_state(book, Place::Kobo),
        cross_point: copy_state(book, Place::CrossPoint),
        unreadable,
        optimized: preferred.is_some_and(|c| c.optimized),
        preferred_place: preferred
            .map(|c| shorten(c.place.label(), 24))
            .unwrap_or_else(|| "None".to_string()),
        preferred_format: preferred
            .map(|c| shorten(c.format.label(), 16))
            .unwrap_or_else(|| "-".to_string()),
        path_label: display_path(library, preferred),
    }
}

fn strip_root(path: &str, root: &str) -> Option<String> {
    let root = root.trim_end_matches('/');
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(str::to_owned)
}

/// Formats a copy's location relative to its configured root for display only; real filesystem
/// paths remain host-side keyed by the opaque `bN` book ID.
fn display_path(library: &Library, copy: Option<&crossload::books::Copy>) -> String {
    let Some(copy) = copy else {
        return String::new();
    };
    let rel = match copy.place {
        Place::Local => library
            .locate(&copy.path)
            .map(|(_, r)| r.to_string())
            .ok()
            .or_else(|| strip_root(&copy.path, &library.books.display))
            .or_else(|| strip_root(&copy.path, &library.import.display))
            .unwrap_or_else(|| {
                copy.path
                    .rsplit('/')
                    .next()
                    .unwrap_or(&copy.path)
                    .to_owned()
            }),
        Place::Kobo => library
            .kobo
            .as_ref()
            .and_then(|k| strip_root(&copy.path, &k.display))
            .unwrap_or_else(|| copy.path.trim_start_matches('/').to_owned()),
        Place::CrossPoint => library
            .card()
            .and_then(|c| strip_root(&copy.path, &c.display))
            .unwrap_or_else(|| copy.path.trim_start_matches('/').to_owned()),
    };
    tail(&rel, 72)
}

fn copy_state(book: &Book, place: Place) -> &'static str {
    match book.copies.iter().find(|c| c.place == place) {
        Some(copy) if copy.sha.is_empty() => "broken",
        Some(copy) if copy.optimized => "optimized",
        Some(_) => "present",
        None => "absent",
    }
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn shorten(text: &str, max_width: usize) -> String {
    let text = clean(text);
    let max_bytes = max_width.saturating_mul(4).max(4);
    if text.width() <= max_width && text.len() <= max_bytes {
        return text;
    }
    let ellipsis = '…';
    let width_limit = max_width.saturating_sub(1);
    let byte_limit = max_bytes.saturating_sub(ellipsis.len_utf8());
    let mut result = String::new();
    let mut w = 0;
    for c in text.chars() {
        let next_w = w + c.width().unwrap_or(0);
        if next_w > width_limit || result.len() + c.len_utf8() > byte_limit {
            break;
        }
        w = next_w;
        result.push(c);
    }
    result.push(ellipsis);
    result
}

fn tail(path: &str, max_width: usize) -> String {
    let path = clean(path);
    let max_bytes = max_width.saturating_mul(4).max(4);
    if path.width() <= max_width && path.len() <= max_bytes {
        return path;
    }
    let ellipsis = '…';
    let width_limit = max_width.saturating_sub(1);
    let byte_limit = max_bytes.saturating_sub(ellipsis.len_utf8());
    let mut kept = String::new();
    let mut w = 0;
    for c in path.chars().rev() {
        let next_w = w + c.width().unwrap_or(0);
        if next_w > width_limit || kept.len() + c.len_utf8() > byte_limit {
            break;
        }
        w = next_w;
        kept.push(c);
    }
    format!("{ellipsis}{}", kept.chars().rev().collect::<String>())
}

fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}
