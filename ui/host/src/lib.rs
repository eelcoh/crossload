//! Host adapter implementing `crossload_ui::Commands` over crossload's existing
//! [`Library`] and [`history::Record`].
//!
//! Safety boundaries enforced here:
//! - Opaque IDs: books (`bN`), ACSM requests (`aN`), and copies (`cN`) are identified to the
//!   punk UI by opaque IDs scoped to the active scan `generation`; raw filesystem paths never
//!   cross the command boundary in requests or replies.
//! - Bounded replies and progress: `catalog.page` and `history.read` stop adding entries before
//!   48 KiB, and every reply and progress string is bounded in both display width and UTF-8 bytes
//!   via `shorten`/`tail`, safely under `punk-tui`'s 64 KiB cap.
//! - Host-side enforcement: `books.copy` re-checks destination eligibility and `confirmPoor`
//!   before writing; `books.remove` delegates to [`crossload::books::remove`], enforcing mounted
//!   card only, at least two copies, not Kobo-locked, not unreadable, and SHA-256 readback match;
//!   `books.edit.save` writes a corrected EPUB copy into the import folder via
//!   [`crossload::books::correct`] while leaving the original untouched.
//! - Mutex discipline: `self.state` is never held across filesystem, device, or network I/O.

use std::sync::{Arc, Mutex};

use ambit_caps::Clock;
use crossload::acsm;
use crossload::books::{self, Book, Library, Place, Scan, Snapshot};
use crossload::cache;
use crossload::config;
use crossload::crosspoint;
use crossload::format::Format;
use crossload::history;
use crossload::metadata;
use crossload::pdf::Verdict;
use crossload::tui::Options;
use crossload_ui::{Commands, WithCommands};
use punk_tui::{Cancel, Job};
use serde::{Deserialize, Serialize};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const MAX_REPLY_BYTES: usize = 48 * 1024;
const MAX_PAGE_ITEMS: usize = 25;
const MAX_HISTORY_ENTRIES: usize = 200;
const MAX_EDIT_FIELD_BYTES: usize = 1024;
const MAX_SETTINGS_FIELD_BYTES: usize = 1024;
const PLACES: [Place; 3] = [Place::Local, Place::Kobo, Place::CrossPoint];
const READER_DEFAULT: &str = "crosspoint.local";

/// Shared handle for reading saved settings after `ambit_tui_native::run` consumes the app.
#[derive(Clone, Default)]
pub struct Restart(Arc<Mutex<Option<config::Defaults>>>);

impl Restart {
    pub fn take(&self) -> Option<config::Defaults> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// Optional configuration/session wiring for the settings dialog (`settings.*`).
#[derive(Clone, Default)]
pub struct SettingsHost {
    pub options: Options,
    pub store: Option<config::Store>,
    pub link: Option<crosspoint::Link>,
}

#[derive(Clone, Debug)]
enum StoredEntry {
    Book(Book),
    Acsm(String),
}

#[derive(Debug, Default)]
struct State {
    generation: u64,
    snapshot: Snapshot,
    entries: Vec<(String, StoredEntry)>,
    books: Vec<BookDto>,
}

/// Implements `crossload_ui::Commands` backed by a real or simulated [`Library`].
pub struct CatalogHost {
    library: Library,
    settings: SettingsHost,
    state: Mutex<State>,
    restart: Restart,
}

impl CatalogHost {
    pub fn new(library: Library) -> Self {
        Self::with_settings(library, SettingsHost::default())
    }

    pub fn with_settings(library: Library, settings: SettingsHost) -> Self {
        Self {
            library,
            settings,
            state: Mutex::new(State::default()),
            restart: Restart::default(),
        }
    }

    /// Returns a handle that stays readable after the host is moved into `punk_tui::App`.
    pub fn restart_handle(&self) -> Restart {
        self.restart.clone()
    }

    /// Returns saved settings if the user completed `settings.save` and the host should restart.
    pub fn restart(&self) -> Option<config::Defaults> {
        self.restart
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn scan_library(&self, cancel: &Cancel) -> Result<Snapshot, String> {
        let mut scan = Scan::new();
        let index = cache::Index::open(self.library.cache.clone(), self.library.clock.clone());
        for place in PLACES {
            if cancel.cancelled() {
                return Err("cancelled".to_string());
            }
            let listing = match self.library.list(place, &index) {
                Ok(listing) => listing,
                Err(err) => {
                    scan.finished(place, Err(self.sanitize_paths(&format!("{err:#}"))));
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
        index.save();
        Ok(scan.snapshot())
    }

    /// Resolves unique opaque entry IDs for `generation`, returning cloned data with the lock
    /// already dropped so callers never hold `self.state` across I/O.
    fn resolve_entries(
        &self,
        generation: u64,
        ids: &[String],
    ) -> Result<(Snapshot, Vec<(String, StoredEntry)>), String> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if generation != state.generation {
            return Err("Library changed; refresh and try again.".to_string());
        }
        let mut seen = Vec::with_capacity(ids.len());
        let mut resolved = Vec::with_capacity(ids.len());
        for id in ids {
            if seen.iter().any(|prev: &String| prev == id) {
                continue;
            }
            if let Some((_, entry)) = state.entries.iter().find(|(eid, _)| eid == id) {
                seen.push(id.clone());
                resolved.push((id.clone(), entry.clone()));
            }
        }
        Ok((state.snapshot.clone(), resolved))
    }

    fn run_copy(
        &self,
        arg: &str,
        is_cancelled: impl Fn() -> bool,
        on_progress: impl Fn(String),
    ) -> Result<String, String> {
        let req: CopyRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let target = parse_place(&req.target)?;
        let (snapshot, resolved) = self.resolve_entries(req.generation, &req.ids)?;
        if resolved.is_empty() {
            return Err("No books selected.".to_string());
        }

        let mut blocked = None;
        let mut kept = Vec::new();
        for (_, entry) in resolved {
            match destination_status(&snapshot, &entry, target) {
                DestState::Ask(_, reason) if !req.confirm_poor => {
                    return Err(shorten(&self.sanitize_paths(&reason), 180));
                }
                DestState::Ready(_) | DestState::Ask(_, _) => kept.push(entry),
                DestState::Blocked(_, reason) => {
                    if blocked.is_none() {
                        blocked = Some(reason);
                    }
                }
            }
        }

        if kept.is_empty() {
            return Err(shorten(
                &self.sanitize_paths(blocked.as_deref().unwrap_or("Nothing left to copy there.")),
                180,
            ));
        }

        let total = kept.len();
        let mut copied = 0usize;
        let mut last = String::new();
        let mut failures = Vec::new();
        let mut stopped = false;

        for (i, entry) in kept.iter().enumerate() {
            if is_cancelled() {
                stopped = true;
                break;
            }
            let entry_title = entry_title(entry);
            let initial_text = if total > 1 {
                format!("{entry_title}…")
            } else {
                match entry {
                    StoredEntry::Acsm(_) => "Fulfilling ACSM and importing EPUB…".to_string(),
                    StoredEntry::Book(_) => {
                        format!("Copying to {} and verifying…", target.label())
                    }
                }
            };
            emit_copy_progress(&on_progress, i, total, &self.sanitize_paths(&initial_text));

            let notes = Mutex::new(Vec::new());
            let progress = |text: &str| {
                let safe = self.sanitize_paths(text);
                if safe.starts_with("Note:")
                    && let Ok(mut list) = notes.lock()
                {
                    list.push(safe.clone());
                }
                emit_copy_progress(&on_progress, i, total, &safe);
            };

            let result = match entry {
                StoredEntry::Book(book) => books::transfer(&self.library, book, target, &progress),
                StoredEntry::Acsm(path) => acsm::fulfil(&self.library, path, &progress),
            };
            let notes = notes.into_inner().unwrap_or_default();
            match result {
                Ok(message) => {
                    copied += 1;
                    last = std::iter::once(self.sanitize_paths(&message))
                        .chain(notes)
                        .collect::<Vec<_>>()
                        .join(" ");
                }
                Err(err) => {
                    let msg = if total > 1 {
                        format!("{entry_title}: {err:#}")
                    } else {
                        format!("{err:#}")
                    };
                    failures.push(self.sanitize_paths(&msg));
                }
            }
        }

        if stopped && copied == 0 && total == 1 {
            return Err("Stopped on request.".to_string());
        }
        if total == 1 && failures.is_empty() {
            return serde_json::to_string(&CopyReply {
                summary: shorten(&self.sanitize_paths(&last), 200),
            })
            .map_err(|e| e.to_string());
        }
        if total == 1 {
            return Err(shorten(&self.sanitize_paths(&failures[0]), 200));
        }

        let mut summary = format!(
            "Copied {} of {} to {}.",
            copied,
            books::books(total),
            target.label()
        );
        if stopped {
            summary.push_str(" Stopped on request.");
        }
        if !failures.is_empty() {
            summary.push_str(&format!(
                " {} failed: {}{}",
                failures.len(),
                failures
                    .iter()
                    .take(2)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("; "),
                if failures.len() > 2 { "; …" } else { "" }
            ));
        }
        serde_json::to_string(&CopyReply {
            summary: shorten(&self.sanitize_paths(&summary), 220),
        })
        .map_err(|e| e.to_string())
    }

    fn sanitize_paths(&self, text: &str) -> String {
        let mut roots: Vec<(&str, &str)> = vec![
            (self.library.books.display.trim_end_matches('/'), "books"),
            (self.library.import.display.trim_end_matches('/'), "import"),
        ];
        if let Some(kobo) = &self.library.kobo {
            roots.push((kobo.display.trim_end_matches('/'), "kobo"));
        }
        if let Some(card) = self.library.card() {
            roots.push((card.display.trim_end_matches('/'), "card"));
        }
        // Replace longer roots first so e.g. import nested inside books maps to `import/`.
        roots.sort_by_key(|(root, _)| std::cmp::Reverse(root.len()));

        let mut out = text.to_owned();
        for (root, label) in roots {
            if root.is_empty() {
                continue;
            }
            out = replace_mount_root(&out, root, label);
        }
        out
    }
}

impl Commands for CatalogHost {
    fn catalog_refresh(&self, _arg: &str, cancel: &Cancel) -> Result<String, String> {
        let snapshot = self.scan_library(cancel)?;
        let places = place_statuses(&snapshot);
        let mut entries = Vec::with_capacity(snapshot.books.len() + snapshot.acsm.len());
        let mut books = Vec::with_capacity(snapshot.books.len() + snapshot.acsm.len());
        for (i, book) in snapshot.books.iter().enumerate() {
            let id = format!("b{i}");
            books.push(to_book_dto(&id, book, &self.library));
            entries.push((id, StoredEntry::Book(book.clone())));
        }
        for (i, path) in snapshot.acsm.iter().enumerate() {
            let id = format!("a{i}");
            books.push(to_acsm_dto(&id, path, &self.library));
            entries.push((id, StoredEntry::Acsm(path.clone())));
        }
        let total = books.len();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.generation += 1;
        let generation = state.generation;
        state.snapshot = snapshot;
        state.entries = entries;
        state.books = books;
        serde_json::to_string(&RefreshReply {
            generation,
            total,
            first_run: self.settings.options.first_run,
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
                detail: shorten(&self.sanitize_paths(&item.detail), 40),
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

    fn books_plan(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
        let req: PlanRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let (snapshot, resolved) = self.resolve_entries(req.generation, &req.ids)?;
        if resolved.is_empty() {
            return Err("No books selected.".to_string());
        }
        let single = resolved.len() == 1;
        let ids: Vec<String> = resolved.iter().map(|(id, _)| id.clone()).collect();
        let wanted_bytes: u64 = resolved
            .iter()
            .filter_map(|(_, entry)| match entry {
                StoredEntry::Book(book) => book.preferred().map(|c| c.size),
                StoredEntry::Acsm(_) => None,
            })
            .sum();

        let title = if single {
            shorten(&format!("Copy to · {}", entry_title(&resolved[0].1)), 48)
        } else {
            shorten(&format!("Copy {} to", books::books(resolved.len())), 48)
        };
        let header = match &resolved[0].1 {
            StoredEntry::Book(book) if single => match book.preferred() {
                Some(copy) => shorten(
                    &format!("from {} · {}", copy.place.label(), format_size(copy.size)),
                    64,
                ),
                None => "no usable copy".to_string(),
            },
            StoredEntry::Acsm(_) if single => "from a local ACSM request".to_string(),
            _ => shorten(
                &format!(
                    "{} marked · {}",
                    books::books(resolved.len()),
                    format_size(wanted_bytes)
                ),
                64,
            ),
        };

        let mut destinations = Vec::with_capacity(3);
        for (key, wire, place) in [
            ("1", "local", Place::Local),
            ("2", "kobo", Place::Kobo),
            ("3", "crossPoint", Place::CrossPoint),
        ] {
            if cancel.cancelled() {
                return Err("cancelled".to_string());
            }
            let mut ready_count = 0usize;
            let mut asking = false;
            let mut hint = String::new();
            let mut reason = String::new();
            let mut blocked_short = String::new();
            for (_, entry) in &resolved {
                match destination_status(&snapshot, entry, place) {
                    DestState::Ready(short) => {
                        ready_count += 1;
                        if hint.is_empty() {
                            hint = short.to_string();
                        }
                    }
                    DestState::Ask(short, full) => {
                        ready_count += 1;
                        asking = true;
                        if hint.is_empty() {
                            hint = short.to_string();
                        }
                        if reason.is_empty() {
                            reason = full;
                        }
                    }
                    DestState::Blocked(short, full) => {
                        if blocked_short.is_empty() {
                            blocked_short = short.to_string();
                        }
                        if reason.is_empty() && ready_count == 0 {
                            reason = full;
                        }
                    }
                }
            }
            let (status, display_hint, display_reason) = if ready_count == 0 {
                ("blocked", blocked_short, reason)
            } else if asking {
                (
                    "ask",
                    if single {
                        hint
                    } else if ready_count == resolved.len() {
                        format!("copy all {ready_count}")
                    } else {
                        format!(
                            "copy {ready_count} of {}, rest {blocked_short}",
                            resolved.len()
                        )
                    },
                    reason,
                )
            } else {
                (
                    "ready",
                    if single {
                        hint
                    } else if ready_count == resolved.len() {
                        format!("copy all {ready_count}")
                    } else {
                        format!(
                            "copy {ready_count} of {}, rest {blocked_short}",
                            resolved.len()
                        )
                    },
                    String::new(),
                )
            };

            let (room_label, room_short) = if ready_count > 0 {
                match books::room(&self.library, place) {
                    Some(free) => (
                        shorten(&format!("{} free", format_size(free)), 24),
                        free < wanted_bytes,
                    ),
                    None => ("free unknown".to_string(), false),
                }
            } else {
                (String::new(), false)
            };

            destinations.push(DestinationDto {
                key,
                place: wire,
                label: shorten(place.label(), 24),
                status,
                hint: shorten(&display_hint, 48),
                reason: shorten(&display_reason, 180),
                room_label,
                room_short,
            });
        }

        serde_json::to_string(&PlanReply {
            generation: req.generation,
            ids,
            title,
            header,
            destinations,
        })
        .map_err(|e| e.to_string())
    }

    fn books_copy(&self, arg: &str, job: &Job) -> Result<String, String> {
        self.run_copy(arg, || job.cancelled(), |msg| job.progress(msg))
    }

    fn books_copies(&self, arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let req: CopiesRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let (_, resolved) = self.resolve_entries(req.generation, std::slice::from_ref(&req.id))?;
        let Some((_, entry)) = resolved.first() else {
            return Err("That book is gone; refresh and look again.".to_string());
        };
        let StoredEntry::Book(book) = entry else {
            return Err("An import request has no copies to delete.".to_string());
        };
        let copies = book
            .copies
            .iter()
            .enumerate()
            .take(9)
            .map(|(idx, copy)| {
                let (can_delete, block_short, block_reason) =
                    match removal_status(&self.library, book, copy) {
                        RemovalState::Ready => (true, String::new(), String::new()),
                        RemovalState::Blocked(short, full) => {
                            (false, shorten(short, 24), shorten(&full, 180))
                        }
                    };
                let state = if copy.sha.is_empty() {
                    "unreadable"
                } else if copy.optimized {
                    "device copy"
                } else {
                    "original"
                };
                CopyInfoDto {
                    copy_id: format!("c{idx}"),
                    place: shorten(copy.place.label(), 24),
                    size_label: shorten(&format_size(copy.size), 24),
                    state,
                    path_label: display_path(&self.library, Some(copy)),
                    can_delete,
                    block_short,
                    block_reason,
                }
            })
            .collect();

        serde_json::to_string(&CopiesReply {
            generation: req.generation,
            book_id: req.id,
            title: shorten(&book.title, 48),
            copies,
        })
        .map_err(|e| e.to_string())
    }

    fn books_remove(&self, arg: &str, job: &Job) -> Result<String, String> {
        let req: RemoveRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let (book, place, path) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if req.generation != state.generation {
                return Err("Library changed; refresh and try again.".to_string());
            }
            let Some((_, StoredEntry::Book(book))) =
                state.entries.iter().find(|(eid, _)| eid == &req.id)
            else {
                return Err("That book is gone; refresh and look again.".to_string());
            };
            let idx = req
                .copy_id
                .strip_prefix('c')
                .and_then(|s| s.parse::<usize>().ok())
                .ok_or_else(|| "That copy is gone; refresh and look again.".to_string())?;
            let Some(copy) = book.copies.get(idx) else {
                return Err("That copy is gone; refresh and look again.".to_string());
            };
            (book.clone(), copy.place, copy.path.clone())
        };

        let progress = |text: &str| {
            if let Ok(json) = serde_json::to_string(&RemoveProgressDto {
                text: shorten(&self.sanitize_paths(text), 120),
            }) {
                job.progress(json);
            }
        };
        match books::remove(&self.library, &book, place, &path, &progress) {
            Ok(msg) => serde_json::to_string(&CopyReply {
                summary: shorten(&self.sanitize_paths(&format!("{msg}.")), 200),
            })
            .map_err(|e| e.to_string()),
            Err(err) => Err(shorten(&self.sanitize_paths(&format!("{err:#}")), 200)),
        }
    }

    fn books_edit_open(&self, arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let req: CopiesRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let (_, resolved) = self.resolve_entries(req.generation, std::slice::from_ref(&req.id))?;
        let Some((_, entry)) = resolved.first() else {
            return Err("That book is gone; refresh and look again.".to_string());
        };
        let StoredEntry::Book(book) = entry else {
            return Err("Only a book's own metadata can be corrected.".to_string());
        };
        let _ = local_epub_copy(book)?;
        serde_json::to_string(&EditDraftReply {
            generation: req.generation,
            book_id: req.id,
            title: check_edit_field("Title", &book.title)?,
            author: check_edit_field("Author", &book.author)?,
            series: check_edit_field("Series", book.series.as_deref().unwrap_or(""))?,
            series_index: check_edit_field("Position", &format_series_index(book.series_index))?,
        })
        .map_err(|e| e.to_string())
    }

    fn books_edit_save(&self, arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let req: EditSaveRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let req_title = check_edit_field("Title", &req.title)?;
        let req_author = check_edit_field("Author", &req.author)?;
        let req_series = check_edit_field("Series", &req.series)?;
        let req_index = check_edit_field("Position", &req.series_index)?;
        let (source_path, before_title, before_author, before_series, before_index) = {
            let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if req.generation != state.generation {
                return Err("Library changed; refresh and try again.".to_string());
            }
            let Some((_, entry)) = state.entries.iter().find(|(eid, _)| eid == &req.id) else {
                return Err("That book is gone; refresh and look again.".to_string());
            };
            let StoredEntry::Book(book) = entry else {
                return Err("Only a book's own metadata can be corrected.".to_string());
            };
            let copy = local_epub_copy(book)?;
            (
                copy.path.clone(),
                check_edit_field("Title", &book.title)?,
                check_edit_field("Author", &book.author)?,
                check_edit_field("Series", book.series.as_deref().unwrap_or(""))?,
                check_edit_field("Position", &format_series_index(book.series_index))?,
            )
        };

        let changed = |next: &str, before: &str| {
            let next = next.trim();
            (next != before.trim()).then(|| next.to_owned())
        };
        let series_changed = changed(&req_series, &before_series);
        let edit = metadata::Edit {
            title: changed(&req_title, &before_title),
            author: changed(&req_author, &before_author),
            series: series_changed.clone(),
            series_index: changed(&req_index, &before_index)
                .or_else(|| series_changed.as_ref().map(|_| req_index.trim().to_owned())),
        };
        if edit.is_empty() {
            return Err("Nothing was changed.".to_string());
        }
        if req_title.trim().is_empty() {
            return Err("A book needs a title.".to_string());
        }
        let idx_trimmed = req_index.trim();
        if !idx_trimmed.is_empty() && !idx_trimmed.parse::<f32>().is_ok_and(f32::is_finite) {
            return Err("A position in a series has to be a number.".to_string());
        }

        match books::correct(&self.library, &source_path, &edit) {
            Ok(msg) => serde_json::to_string(&CopyReply {
                summary: shorten(&self.sanitize_paths(&msg), 200),
            })
            .map_err(|e| e.to_string()),
            Err(err) => Err(shorten(&self.sanitize_paths(&format!("{err:#}")), 200)),
        }
    }

    fn settings_open(&self, _arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let opts = &self.settings.options;
        let home = opts.home.as_deref();
        let browse = abbreviate_home(&opts.browse, home);
        let output = abbreviate_home(&opts.output, home);
        let device = opts
            .device
            .as_deref()
            .map(|p| abbreviate_home(p, home))
            .unwrap_or_default();
        let reader = opts
            .send_to
            .clone()
            .unwrap_or_else(|| READER_DEFAULT.to_owned());
        let copy_to = opts
            .copy_to
            .as_deref()
            .map(|p| abbreviate_home(p, home))
            .unwrap_or_default();
        let folder = opts.folder.clone();

        let marks = SettingsMarksDto {
            browse: launched_mark(0, &browse, Some(opts.opened.books), home),
            output: launched_mark(1, &output, Some(opts.opened.import), home),
            device: launched_mark(2, &device, opts.opened.kobo, home),
            card: launched_mark(4, &copy_to, opts.opened.card, home),
        };
        let given = SettingsValuesDto {
            browse: opts.given[0].unwrap_or_default().to_owned(),
            output: opts.given[1].unwrap_or_default().to_owned(),
            device: opts.given[2].unwrap_or_default().to_owned(),
            reader: opts.given[3].unwrap_or_default().to_owned(),
            copy_to: opts.given[4].unwrap_or_default().to_owned(),
            folder: opts.given[5].unwrap_or_default().to_owned(),
        };
        let values = SettingsValuesDto {
            browse: check_settings_field("Books folder", &browse)?,
            output: check_settings_field("Import folder", &output)?,
            device: check_settings_field("Kobo mount", &device)?,
            reader: check_settings_field("Reader address", &reader)?,
            copy_to: check_settings_field("Reader card mount", &copy_to)?,
            folder: check_settings_field("Reader base folder", &folder)?,
        };
        let config_path = shorten(&abbreviate_home(&opts.config, home), 120);
        serde_json::to_string(&SettingsDraftReply {
            first_run: opts.first_run,
            config_path,
            values,
            marks,
            given,
        })
        .map_err(|e| e.to_string())
    }

    fn settings_detect(&self, _arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let mut devices = Vec::new();
        for path in &self.settings.options.kobos {
            let cleaned = check_settings_field("Kobo mount", path)?;
            devices.push(cleaned);
            let candidate = DetectedDevicesReply {
                devices: devices.clone(),
            };
            if serde_json::to_vec(&candidate)
                .map_err(|e| e.to_string())?
                .len()
                > MAX_REPLY_BYTES
            {
                devices.pop();
                break;
            }
        }
        serde_json::to_string(&DetectedDevicesReply { devices }).map_err(|e| e.to_string())
    }

    fn settings_test(&self, arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let req: SettingsTestRequest = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let address = check_settings_field("Reader address", &req.address)?;
        let folder = check_settings_field("Reader base folder", &req.folder)?;
        let address = address.trim();
        if address.is_empty() {
            return Err("Enter a reader address first (for example crosspoint.local)".to_string());
        }
        let link = self
            .settings
            .link
            .as_ref()
            .ok_or_else(|| "This session may not reach a reader".to_string())?;
        let parsed = crosspoint::Address::parse(address, &folder)
            .map_err(|e| shorten(&format!("{e:#}"), 200))?;
        let reader = crosspoint::Reader::new(parsed, link.clone());
        let status = reader
            .status()
            .map_err(|e| shorten(&format!("{e:#}"), 200))?;
        serde_json::to_string(&SettingsMessageReply {
            message: shorten(
                &format!(
                    "Connected to {} at {address} · CrossPoint {}",
                    status.device, status.version
                ),
                200,
            ),
        })
        .map_err(|e| e.to_string())
    }

    fn settings_save(&self, arg: &str, _cancel: &Cancel) -> Result<String, String> {
        let req: SettingsValuesDto = serde_json::from_str(arg).map_err(|e| e.to_string())?;
        let browse = check_settings_field("Books folder", &req.browse)?;
        let output = check_settings_field("Import folder", &req.output)?;
        let device = check_settings_field("Kobo mount", &req.device)?;
        let reader = check_settings_field("Reader address", &req.reader)?;
        let copy_to = check_settings_field("Reader card mount", &req.copy_to)?;
        let folder = check_settings_field("Reader base folder", &req.folder)?;

        let home = self.settings.options.home.as_deref();
        for (label, required, value) in [
            ("Books folder", true, browse.trim()),
            ("Import folder", true, output.trim()),
            ("Kobo mount", false, device.trim()),
            ("Reader card mount", false, copy_to.trim()),
        ] {
            if value.is_empty() {
                if required {
                    return Err(format!("{label}: not set"));
                }
                continue;
            }
            let expanded = expand_home(value, home);
            if !expanded.starts_with('/') {
                return Err(format!("{label}: must start with / or ~/"));
            }
        }

        let address = match reader.trim() {
            "" => READER_DEFAULT,
            addr => addr,
        };
        crosspoint::Address::parse(address, "/").map_err(|e| shorten(&format!("{e:#}"), 200))?;
        crosspoint::Address::parse(address, &folder)
            .map_err(|e| shorten(&format!("{e:#}"), 200))?;

        let opt = |s: &str| {
            let trimmed = s.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let mut defaults = config::Defaults {
            browse: opt(&browse),
            output: opt(&output),
            device: opt(&device),
            reader: opt(&reader),
            copy_to: opt(&copy_to),
            folder: Some(folder),
            // Carry through settings this panel does not edit.
            kepub: self.settings.options.defaults.kepub,
            profile: self.settings.options.defaults.profile.clone(),
            catalog: self.settings.options.defaults.catalog.clone(),
        };
        defaults
            .normalize(home)
            .map_err(|e| shorten(&format!("{e:#}"), 200))?;

        let store = self
            .settings
            .store
            .as_ref()
            .ok_or_else(|| "This session has no settings file to save to".to_string())?;
        defaults
            .save(store)
            .map_err(|e| shorten(&format!("{e:#}"), 200))?;

        *self.restart.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(defaults);

        serde_json::to_string(&SettingsMessageReply {
            message: "Settings saved; starting again with them…".to_string(),
        })
        .map_err(|e| e.to_string())
    }
}

/// Builds the punk-lang crossload app wired to `library` and `clock`.
pub fn init(library: Library, clock: impl Clock) -> punk_tui::App {
    crossload_ui::init(clock).with_commands(CatalogHost::new(library))
}

/// Builds the punk-lang crossload app wired to `library`, `settings`, and `clock`.
pub fn init_with_settings(
    library: Library,
    settings: SettingsHost,
    clock: impl Clock,
) -> punk_tui::App {
    init_app(library, settings, clock).0
}

/// Builds the punk-lang crossload app together with a [`Restart`] handle readable after the host
/// runtime consumes the app.
pub fn init_app(
    library: Library,
    settings: SettingsHost,
    clock: impl Clock,
) -> (punk_tui::App, Restart) {
    let host = CatalogHost::with_settings(library, settings);
    let restart = host.restart_handle();
    let app = crossload_ui::init(clock).with_commands(host);
    (app, restart)
}

#[derive(Debug, Deserialize)]
struct PageRequest {
    generation: u64,
    from: usize,
}

#[derive(Debug, Deserialize)]
struct PlanRequest {
    generation: u64,
    ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyRequest {
    generation: u64,
    ids: Vec<String>,
    target: String,
    confirm_poor: bool,
}

#[derive(Debug, Deserialize)]
struct CopiesRequest {
    generation: u64,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveRequest {
    generation: u64,
    id: String,
    copy_id: String,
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
#[serde(rename_all = "camelCase")]
struct RefreshReply {
    generation: u64,
    total: usize,
    first_run: bool,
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

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DestinationDto {
    key: &'static str,
    place: &'static str,
    label: String,
    status: &'static str,
    hint: String,
    reason: String,
    room_label: String,
    room_short: bool,
}

#[derive(Debug, Serialize)]
struct PlanReply {
    generation: u64,
    ids: Vec<String>,
    title: String,
    header: String,
    destinations: Vec<DestinationDto>,
}

#[derive(Debug, Serialize)]
struct CopyProgressDto {
    done: usize,
    total: usize,
    text: String,
}

#[derive(Debug, Serialize)]
struct RemoveProgressDto {
    text: String,
}

#[derive(Debug, Serialize)]
struct CopyReply {
    summary: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CopyInfoDto {
    copy_id: String,
    place: String,
    size_label: String,
    state: &'static str,
    path_label: String,
    can_delete: bool,
    block_short: String,
    block_reason: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CopiesReply {
    generation: u64,
    book_id: String,
    title: String,
    copies: Vec<CopyInfoDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EditSaveRequest {
    generation: u64,
    id: String,
    title: String,
    author: String,
    series: String,
    series_index: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EditDraftReply {
    generation: u64,
    book_id: String,
    title: String,
    author: String,
    series: String,
    series_index: String,
}

fn local_epub_copy(book: &Book) -> Result<&books::Copy, String> {
    let copy = book
        .copies
        .iter()
        .find(|copy| copy.place == Place::Local && copy.format.rewritten())
        .ok_or_else(|| "Only a local EPUB can be corrected; copy it here first.".to_string())?;
    if copy.sha.is_empty() {
        return Err(
            "This copy could not be read during discovery; resolve that first.".to_string(),
        );
    }
    Ok(copy)
}

fn format_series_index(index: Option<f32>) -> String {
    match index.filter(|i| i.is_finite()) {
        Some(idx) if idx.fract() == 0.0 => format!("{}", idx as i64),
        Some(idx) => format!("{idx}"),
        None => String::new(),
    }
}

fn check_edit_field(label: &str, value: &str) -> Result<String, String> {
    let cleaned = clean(value);
    if cleaned.len() > MAX_EDIT_FIELD_BYTES {
        return Err(format!("{label} is too long to edit here (over 1 KiB)."));
    }
    Ok(cleaned)
}

#[derive(Debug, Serialize)]
struct SettingsMarkDto {
    glyph: &'static str,
    word: &'static str,
    tone: &'static str,
}

impl SettingsMarkDto {
    const fn silent() -> Self {
        Self {
            glyph: "",
            word: "",
            tone: "silent",
        }
    }
}

#[derive(Debug, Serialize)]
struct SettingsMarksDto {
    browse: SettingsMarkDto,
    output: SettingsMarkDto,
    device: SettingsMarkDto,
    card: SettingsMarkDto,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsValuesDto {
    browse: String,
    output: String,
    device: String,
    reader: String,
    copy_to: String,
    folder: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsDraftReply {
    first_run: bool,
    config_path: String,
    values: SettingsValuesDto,
    marks: SettingsMarksDto,
    given: SettingsValuesDto,
}

#[derive(Debug, Serialize)]
struct DetectedDevicesReply {
    devices: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct SettingsTestRequest {
    address: String,
    folder: String,
}

#[derive(Debug, Serialize)]
struct SettingsMessageReply {
    message: String,
}

fn check_settings_field(label: &str, value: &str) -> Result<String, String> {
    let cleaned = clean(value);
    if cleaned.len() > MAX_SETTINGS_FIELD_BYTES {
        return Err(format!("{label} is too long to edit here (over 1 KiB)."));
    }
    Ok(cleaned)
}

fn expand_home(value: &str, home: Option<&str>) -> String {
    match (value.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.trim_end_matches('/'))
        }
        _ => value.to_owned(),
    }
}

fn abbreviate_home(path: &str, home: Option<&str>) -> String {
    let rest = home.and_then(|home| {
        let home = home.trim_end_matches('/');
        path.strip_prefix(home)
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    });
    match rest {
        Some("") | Some("/") => "~".to_owned(),
        Some(rest) => format!("~{rest}"),
        None => path.to_owned(),
    }
}

fn launched_mark(
    index: usize,
    value: &str,
    opened: Option<bool>,
    home: Option<&str>,
) -> SettingsMarkDto {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return if index == 0 || index == 1 {
            SettingsMarkDto {
                glyph: "✗",
                word: "not set",
                tone: "bad",
            }
        } else {
            SettingsMarkDto::silent()
        };
    }
    let expanded = expand_home(trimmed, home);
    if !expanded.starts_with('/') {
        return SettingsMarkDto {
            glyph: "✗",
            word: "must start with / or ~/",
            tone: "bad",
        };
    }
    match (index, opened) {
        (2, Some(true)) => SettingsMarkDto {
            glyph: "✓",
            word: "Kobo found",
            tone: "good",
        },
        (2, _) => SettingsMarkDto {
            glyph: "⚠",
            word: "no Kobo here now",
            tone: "warn",
        },
        (4, Some(false) | None) => SettingsMarkDto {
            glyph: "⚠",
            word: "not mounted now",
            tone: "warn",
        },
        (_, Some(true)) => SettingsMarkDto {
            glyph: "✓",
            word: "folder found",
            tone: "good",
        },
        (1, _) => SettingsMarkDto {
            glyph: "·",
            word: "created on first import",
            tone: "note",
        },
        _ => SettingsMarkDto {
            glyph: "✗",
            word: "not found",
            tone: "bad",
        },
    }
}

enum DestState {
    Ready(&'static str),
    Ask(&'static str, String),
    Blocked(&'static str, String),
}

enum RemovalState {
    Ready,
    Blocked(&'static str, String),
}

fn parse_place(s: &str) -> Result<Place, String> {
    match s {
        "local" => Ok(Place::Local),
        "kobo" => Ok(Place::Kobo),
        "crossPoint" => Ok(Place::CrossPoint),
        other => Err(shorten(&format!("Unknown destination: {other}"), 80)),
    }
}

fn entry_title(entry: &StoredEntry) -> String {
    match entry {
        StoredEntry::Book(book) => book.title.clone(),
        StoredEntry::Acsm(path) => path.rsplit('/').next().unwrap_or(path).to_string(),
    }
}

fn emit_copy_progress(on_progress: &impl Fn(String), done: usize, total: usize, text: &str) {
    if let Ok(json) = serde_json::to_string(&CopyProgressDto {
        done,
        total,
        text: shorten(text, 120),
    }) {
        on_progress(json);
    }
}

fn destination_status(snapshot: &Snapshot, entry: &StoredEntry, target: Place) -> DestState {
    let not_connected = snapshot
        .status
        .iter()
        .any(|(p, s)| *p == target && s == "Not connected");
    if not_connected {
        return DestState::Blocked(
            "not connected",
            format!("{} is not connected.", target.label()),
        );
    }
    if target != Place::Local && !snapshot.ready(target) {
        return DestState::Blocked(
            "unavailable",
            format!("{} is unavailable or still being checked.", target.label()),
        );
    }
    match entry {
        StoredEntry::Acsm(_) if target != Place::Local => DestState::Blocked(
            "local first",
            "Import the ACSM locally first, then refresh to copy its EPUB.".to_string(),
        ),
        StoredEntry::Acsm(_) => DestState::Ready("fulfil ACSM"),
        StoredEntry::Book(book) => {
            if book.has(target) {
                return DestState::Blocked(
                    "already here",
                    format!("A copy is already in {}.", target.label()),
                );
            }
            if target == Place::CrossPoint
                && let Some(copy) = book.preferred().filter(|c| !c.format.shown_on_reader())
            {
                return match (copy.format, &copy.verdict) {
                    (Format::Pdf, Some(Verdict::Good)) => DestState::Ready("convert to EPUB, copy"),
                    (Format::Pdf, Some(verdict @ Verdict::Poor(_))) => DestState::Ask(
                        "converts poorly",
                        format!(
                            "{} can become an EPUB, but {}. The PDF is kept either way.",
                            book.title,
                            verdict.because()
                        ),
                    ),
                    (Format::Pdf, Some(verdict)) => DestState::Blocked(
                        "cannot be converted",
                        format!("This PDF cannot become an EPUB: {}.", verdict.because()),
                    ),
                    (Format::Pdf, None) => DestState::Blocked(
                        "not read yet",
                        "This PDF has not been read yet; refresh and try again.".to_string(),
                    ),
                    (format, _) => DestState::Blocked(
                        "reader shows only EPUB",
                        format!(
                            "The reader stores a {} but never lists one, and a {} cannot become an EPUB.",
                            format.label(),
                            format.label()
                        ),
                    ),
                };
            }
            DestState::Ready(if target == Place::CrossPoint {
                "copy, optimized"
            } else {
                "copy"
            })
        }
    }
}

fn removal_status(library: &Library, book: &Book, copy: &books::Copy) -> RemovalState {
    if book.copies.len() < 2 {
        return RemovalState::Blocked(
            "only copy",
            format!(
                "This is the only copy of {}; copy it somewhere else first.",
                book.title
            ),
        );
    }
    if copy.locked {
        return RemovalState::Blocked(
            "Kobo library",
            "The Kobo database lists this book; remove it on the Kobo itself.".to_string(),
        );
    }
    if copy.sha.is_empty() {
        return RemovalState::Blocked(
            "unreadable",
            "This copy could not be read, so it cannot be identified.".to_string(),
        );
    }
    if copy.place == Place::CrossPoint && library.card().is_none() {
        return RemovalState::Blocked(
            "needs the card",
            "Deleting over Wi-Fi is not supported; mount the reader's card.".to_string(),
        );
    }
    if copy.place != Place::CrossPoint {
        return RemovalState::Blocked(
            "add only",
            format!(
                "Crossload only adds books to {}; delete this copy there yourself.",
                copy.place.label()
            ),
        );
    }
    RemovalState::Ready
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

fn to_book_dto(id: &str, book: &Book, library: &Library) -> BookDto {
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
        id: id.to_string(),
        title: shorten(&book.title, 80),
        author: shorten(&book.author, 48),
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

fn to_acsm_dto(id: &str, path: &str, library: &Library) -> BookDto {
    let basename = path.rsplit('/').next().unwrap_or(path);
    BookDto {
        id: id.to_string(),
        title: shorten(basename, 80),
        author: String::new(),
        series: String::new(),
        series_key: "1".to_string(),
        kind: "ACSM".to_string(),
        detail: "ACSM".to_string(),
        local: "acsm",
        kobo: "absent",
        cross_point: "absent",
        unreadable: false,
        optimized: false,
        preferred_place: "Local".to_string(),
        preferred_format: "ACSM".to_string(),
        path_label: display_local_path(library, path),
    }
}

fn replace_mount_root(text: &str, root: &str, label: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(root) {
        let before = rest[..pos].chars().next_back();
        let after = rest[pos + root.len()..].chars().next();
        let starts_boundary =
            before.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.' | '/'));
        let ends_boundary =
            after.is_none_or(|c| !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.'));
        if starts_boundary && ends_boundary {
            out.push_str(&rest[..pos]);
            out.push_str(label);
        } else {
            out.push_str(&rest[..pos + root.len()]);
        }
        rest = &rest[pos + root.len()..];
    }
    out.push_str(rest);
    out
}

fn strip_root(path: &str, root: &str) -> Option<String> {
    let root = root.trim_end_matches('/');
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .map(str::to_owned)
}

fn display_local_path(library: &Library, path: &str) -> String {
    let rel = library
        .locate(path)
        .map(|(_, r)| r.to_string())
        .ok()
        .or_else(|| strip_root(path, &library.books.display))
        .or_else(|| strip_root(path, &library.import.display))
        .unwrap_or_else(|| path.rsplit('/').next().unwrap_or(path).to_owned());
    tail(&rel, 72)
}

/// Formats a copy's location relative to its configured root for display only; real filesystem
/// paths remain host-side keyed by opaque IDs.
fn display_path(library: &Library, copy: Option<&books::Copy>) -> String {
    let Some(copy) = copy else {
        return String::new();
    };
    let rel = match copy.place {
        Place::Local => return display_local_path(library, &copy.path),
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

#[cfg(test)]
mod tests {
    use super::*;
    use ambit_caps_dir::RelPath;
    use ambit_caps_sim::SimDir;
    use ambit_tui_sim::SimClock;
    use crossload::books::{Folder, Settings};
    use crossload::history::Record;
    use crossload::inventory::{Card, Destination};
    use crossload::kobo;
    use crossload_adobe::SimAdept;
    use crossload_kobo::SimKobo;
    use std::io::{Cursor, Write};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::UNIX_EPOCH;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn test_epub(title: &str, author: &str) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        let opf = format!(
            "<package xmlns:dc='http://purl.org/dc/elements/1.1/'>\
             <metadata><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator></metadata>\
             <manifest><item id='c' href='chapter.xhtml' media-type='application/xhtml+xml'/></manifest>\
             <spine><itemref idref='c'/></spine></package>"
        );
        for (name, value) in [
            ("mimetype", "application/epub+zip".to_owned()),
            (
                "META-INF/container.xml",
                "<container><rootfiles><rootfile full-path='book.opf'/></rootfiles></container>"
                    .to_owned(),
            ),
            ("book.opf", opf),
            (
                "chapter.xhtml",
                format!("<html><head/><body><p>{title}</p></body></html>"),
            ),
        ] {
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            zip.start_file(name, options).unwrap();
            zip.write_all(value.as_bytes()).unwrap();
        }
        zip.finish().unwrap().into_inner()
    }

    #[test]
    fn multi_book_copy_cancellation_stops_between_books() {
        let books_dir = SimDir::new();
        let import_dir = SimDir::new();
        let card_dir = SimDir::new();
        let kobo_dir = SimDir::new();
        let state_dir = SimDir::new();
        for (title, author) in [("A", "One"), ("B", "Two"), ("C", "Three")] {
            books_dir.file(&format!("{title}.epub"), test_epub(title, author));
        }
        let clock = SimClock::at(UNIX_EPOCH);
        let library = Library {
            settings: Settings {
                organized: true,
                ..Settings::default()
            },
            books: Folder {
                dir: Arc::new(books_dir),
                display: "/books".to_string(),
            },
            import: Folder {
                dir: Arc::new(import_dir),
                display: "/import".to_string(),
            },
            kobo: Some(kobo::Device {
                dir: Arc::new(kobo_dir),
                db: Arc::new(SimKobo::new()),
                display: "/kobo".to_string(),
            }),
            reader: Some(Destination::Card(Card {
                dir: Arc::new(card_dir.clone()),
                display: "/card".to_string(),
            })),
            adept: Arc::new(SimAdept::new()),
            cache: None,
            history: Some(Record {
                dir: Arc::new(state_dir),
                file: RelPath::parse(history::FILE).unwrap(),
            }),
            clock: Arc::new(clock),
            unavailable: vec![],
        };

        let host = CatalogHost::new(library);
        let cancel = Cancel::default();
        let refresh: serde_json::Value =
            serde_json::from_str(&host.catalog_refresh("{}", &cancel).unwrap()).unwrap();
        let generation = refresh["generation"].as_u64().unwrap();
        let page: serde_json::Value = serde_json::from_str(
            &host
                .catalog_page(
                    &serde_json::json!({ "generation": generation, "from": 0 }).to_string(),
                    &cancel,
                )
                .unwrap(),
        )
        .unwrap();
        let mut ids: Vec<(String, String)> = page["books"]
            .as_array()
            .unwrap()
            .iter()
            .map(|b| {
                (
                    b["title"].as_str().unwrap().to_string(),
                    b["id"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        ids.sort_by(|a, b| a.0.cmp(&b.0));
        let ordered_ids: Vec<String> = ids.into_iter().map(|(_, id)| id).collect();

        let stop = AtomicBool::new(false);
        let req = serde_json::json!({
            "generation": generation,
            "ids": ordered_ids,
            "target": "crossPoint",
            "confirmPoor": false,
        })
        .to_string();
        let reply: serde_json::Value = serde_json::from_str(
            &host
                .run_copy(
                    &req,
                    || stop.load(Ordering::Relaxed),
                    |progress_json| {
                        let p: serde_json::Value = serde_json::from_str(&progress_json).unwrap();
                        if p["text"].as_str().is_some_and(|t| t.contains("A…")) {
                            stop.store(true, Ordering::Relaxed);
                        }
                    },
                )
                .unwrap(),
        )
        .unwrap();

        assert_eq!(
            reply["summary"].as_str(),
            Some("Copied 1 of 3 books to CrossPoint. Stopped on request.")
        );
        assert!(card_dir.read("One/A.epub").is_some());
        assert!(card_dir.read("Two/B.epub").is_none());
        assert!(card_dir.read("Three/C.epub").is_none());
    }

    #[test]
    fn sanitize_paths_replaces_all_roots_longest_first_with_boundaries() {
        let books_dir = SimDir::new();
        let import_dir = SimDir::new();
        let card_dir = SimDir::new();
        let kobo_dir = SimDir::new();
        let clock = SimClock::at(UNIX_EPOCH);
        let library = Library {
            settings: Settings::default(),
            books: Folder {
                dir: Arc::new(books_dir),
                display: "/home/alice/Books".to_string(),
            },
            import: Folder {
                dir: Arc::new(import_dir),
                display: "/home/alice/Books/Import".to_string(),
            },
            kobo: Some(kobo::Device {
                dir: Arc::new(kobo_dir),
                db: Arc::new(SimKobo::new()),
                display: "/media/alice/KOBOeReader".to_string(),
            }),
            reader: Some(Destination::Card(Card {
                dir: Arc::new(card_dir),
                display: "/media/alice/CARD".to_string(),
            })),
            adept: Arc::new(SimAdept::new()),
            cache: None,
            history: None,
            clock: Arc::new(clock),
            unavailable: vec![],
        };
        let host = CatalogHost::new(library);

        assert_eq!(
            host.sanitize_paths("Saved /home/alice/Books/Import/dune.epub"),
            "Saved import/dune.epub"
        );
        assert_eq!(
            host.sanitize_paths("Failed reading /home/alice/Books/dune.epub"),
            "Failed reading books/dune.epub"
        );
        assert_eq!(
            host.sanitize_paths("Copied to /media/alice/KOBOeReader/Dune.kepub.epub"),
            "Copied to kobo/Dune.kepub.epub"
        );
        assert_eq!(
            host.sanitize_paths("Cannot open /media/alice/CARD: disconnected"),
            "Cannot open card: disconnected"
        );
        assert_eq!(
            host.sanitize_paths("Copied to /media/alice/CARD/Author/Book.epub (verified)"),
            "Copied to card/Author/Book.epub (verified)"
        );
        // Must not corrupt sibling prefixes or nested unrelated paths.
        assert_eq!(
            host.sanitize_paths(
                "Left /home/alice/Bookshelf/a.epub and /mnt/home/alice/Books/b.epub"
            ),
            "Left /home/alice/Bookshelf/a.epub and /mnt/home/alice/Books/b.epub"
        );
    }
}
