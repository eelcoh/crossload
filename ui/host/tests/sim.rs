//! Parity tests for crossload's punk-lang TUI (`ui/src/Main.punk`), driven on ambit's
//! deterministic `Sim` terminal against simulated `Library` and `history::Record`.

use std::io::{Cursor, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use ambit_caps_dir::{Dir, RelPath};
use ambit_caps_sim::SimDir;
use ambit_tui::KeyCode;
use ambit_tui_sim::{Sim, SimClock};
use crossload::books::{Folder, Library, Place, Settings};
use crossload::history::{self, Entry, Record};
use crossload::inventory::{Card, Destination};
use crossload::kobo;
use crossload_adobe::SimAdept;
use crossload_kobo::SimKobo;
use crossload_punk_host::{CatalogHost, init};
use crossload_ui::{Commands, WithCommands};
use lopdf::{Document, Object, Stream, dictionary};
use punk_tui::{App, Cancel, Job};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn epub_with_series(title: &str, author: &str, series: Option<(&str, &str)>) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    let series_meta = match series {
        Some((name, index)) => format!(
            "<meta name='calibre:series' content='{name}'/>\
             <meta name='calibre:series_index' content='{index}'/>"
        ),
        None => String::new(),
    };
    let opf = format!(
        "<package xmlns:dc='http://purl.org/dc/elements/1.1/'>\
         <metadata><dc:title>{title}</dc:title><dc:creator>{author}</dc:creator>{series_meta}</metadata>\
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
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        zip.start_file(name, options).unwrap();
        zip.write_all(value.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn epub(title: &str, author: &str) -> Vec<u8> {
    epub_with_series(title, author, None)
}

/// Builds a one-page two-column PDF that crossload classifies as `Verdict::Poor(_)`.
fn poor_pdf() -> Vec<u8> {
    const LINE: &str = "(the quick brown fox jumps over a lazy dog) Tj";
    let content = format!(
        "BT /F1 1 Tf 11 0 0 11 50 700 Tm {LINE} 0 -1.2 TD {LINE} 0 -1.2 TD {LINE} \
         20 40 TD {LINE} 0 -1.2 TD {LINE} 0 -1.2 TD {LINE} ET"
    );
    let mut document = Document::with_version("1.5");
    let pages_id = document.new_object_id();
    let contents = document.add_object(Stream::new(dictionary! {}, content.into_bytes()));
    let page_id = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => pages_id,
        "Contents" => contents,
        "MediaBox" => vec![0.into(), 0.into(), 510.into(), 800.into()],
    });
    document.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => vec![page_id.into()],
            "Count" => 1,
        }),
    );
    let catalog = document.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    document.trailer.set("Root", catalog);
    let mut out = Vec::new();
    document.save_to(&mut out).unwrap();
    out
}

struct Fixture {
    books: SimDir,
    import: SimDir,
    card: SimDir,
    kobo_dir: SimDir,
    state: SimDir,
    adept: SimAdept,
    clock: SimClock,
}

impl Fixture {
    fn new() -> Self {
        Self {
            books: SimDir::new(),
            import: SimDir::new(),
            card: SimDir::new(),
            kobo_dir: SimDir::new(),
            state: SimDir::new(),
            adept: SimAdept::new(),
            clock: SimClock::at(UNIX_EPOCH),
        }
    }

    fn library(&self) -> Library {
        Library {
            settings: Settings {
                organized: true,
                ..Settings::default()
            },
            books: Folder {
                dir: Arc::new(self.books.clone()),
                display: "/books".to_string(),
            },
            import: Folder {
                dir: Arc::new(self.import.clone()),
                display: "/import".to_string(),
            },
            kobo: Some(kobo::Device {
                dir: Arc::new(self.kobo_dir.clone()),
                db: Arc::new(SimKobo::new()),
                display: "/kobo".to_string(),
            }),
            reader: Some(Destination::Card(Card {
                dir: Arc::new(self.card.clone()),
                display: "/card".to_string(),
            })),
            adept: Arc::new(self.adept.clone()),
            cache: None,
            history: Some(Record {
                dir: Arc::new(self.state.clone()),
                file: RelPath::parse(history::FILE).unwrap(),
            }),
            clock: Arc::new(self.clock.clone()),
            unavailable: vec![],
        }
    }

    fn start(&self, width: u16, height: u16) -> Sim<App> {
        Sim::new(
            init(self.library(), self.clock.clone()),
            self.clock.clone(),
            width,
            height,
        )
    }

    fn add_history(&self, at: u64, title: &str, to: Place, ok: bool, detail: &str) {
        let rec = Record {
            dir: Arc::new(self.state.clone()),
            file: RelPath::parse(history::FILE).unwrap(),
        };
        history::record(
            Some(&rec),
            &Entry {
                at,
                title: title.to_string(),
                author: String::new(),
                from: Place::Local,
                to,
                bytes: 1024,
                ok,
                detail: detail.to_string(),
            },
        );
    }
}

#[test]
fn scans_all_places_and_shows_pills_table_and_details() {
    let fx = Fixture::new();
    fx.books.file("dune.epub", epub("Dune", "Frank Herbert"));
    fx.card
        .file("Frank Herbert/Dune.epub", epub("Dune", "Frank Herbert"));
    fx.kobo_dir
        .file("piranesi.epub", epub("Piranesi", "Susanna Clarke"));

    let sim = fx.start(90, 24);
    let screen = sim.screen();
    assert!(screen.contains("Crossload"), "{screen}");
    assert!(screen.contains("Local 1"), "{screen}");
    assert!(screen.contains("Kobo 1"), "{screen}");
    assert!(screen.contains("CrossPoint 1"), "{screen}");
    assert!(screen.contains("Dune"), "{screen}");
    assert!(screen.contains("Piranesi"), "{screen}");
    assert!(screen.contains("L K C"), "{screen}");
    assert!(screen.contains("Library ready."), "{screen}");
    assert!(screen.contains("Frank Herbert"), "{screen}");
    assert!(screen.contains("dune.epub"), "{screen}");
    assert!(!screen.contains("/books/"), "{screen}");
    assert!(fx.import.read("Dune.epub").is_none());
}

#[test]
fn pages_more_than_one_page_of_books() {
    let fx = Fixture::new();
    for i in 0..32 {
        let title = format!("Book {i:02}");
        fx.books
            .file(&format!("book-{i:02}.epub"), epub(&title, "Author"));
    }

    let sim = fx.start(90, 24);
    let screen = sim.screen();
    assert!(screen.contains("32 of 32"), "{screen}");
    assert!(screen.contains("Book 00"), "{screen}");
    assert!(screen.contains("Library ready."), "{screen}");
}

#[test]
fn sort_search_and_marking_preserve_state() {
    let fx = Fixture::new();
    fx.books.file("zebra.epub", epub("Zebra", "Aaron Writer"));
    fx.books.file("alpha.epub", epub("Alpha", "Zoe Author"));

    let mut sim = fx.start(90, 24);
    assert!(sim.screen().contains("2 of 2"));
    assert!(sim.screen().contains("title ↑"));

    // Mark "Alpha" (first row when sorted by title).
    sim.key(' ');
    assert!(sim.screen().contains("✓ 1 marked"), "{}", sim.screen());

    // Sort by author: "Zebra" moves first, "Alpha" remains selected & marked.
    sim.key('s');
    let screen = sim.screen();
    assert!(screen.contains("author ↑"), "{screen}");
    assert!(screen.contains("✓ 1 marked"), "{screen}");
    assert!(screen.contains("Alpha · Zoe Author"), "{screen}");

    // Search by author: hides "Alpha", keeps it marked.
    sim.key('/').keys("author:aaron").key(KeyCode::Enter);
    let screen = sim.screen();
    assert!(screen.contains("1 of 2"), "{screen}");
    assert!(screen.contains("Zebra"), "{screen}");
    assert!(screen.contains("✓ 1 marked"), "{screen}");

    // Clear search with '/' + Ctrl+U + Enter.
    sim.key('/')
        .key(ambit_tui::Key::ctrl('u'))
        .key(KeyCode::Enter);
    assert!(sim.screen().contains("2 of 2"), "{}", sim.screen());

    // 'a' marks both, then 'a' clears both.
    sim.key('a');
    assert!(sim.screen().contains("✓ 2 marked"), "{}", sim.screen());
    sim.key('a');
    assert!(!sim.screen().contains("marked"), "{}", sim.screen());
}

#[test]
fn filter_help_and_history_overlays_guard_shortcuts_and_render_cleanly() {
    let fx = Fixture::new();
    fx.books.file("dune.epub", epub("Dune", "Frank Herbert"));
    fx.kobo_dir
        .file("piranesi.epub", epub("Piranesi", "Susanna Clarke"));
    fx.add_history(1_709_164_800, "Dune", Place::CrossPoint, true, "ok");
    fx.add_history(1_709_164_900, "Piranesi", Place::Kobo, false, "disk full");

    let mut sim = fx.start(90, 24);
    assert!(sim.screen().contains("2 of 2"));

    // Filter overlay: 'q' closes overlay instead of quitting; '2' picks "Missing from Local".
    sim.key('f');
    assert!(
        sim.screen().contains("Filter · ↑/↓ Enter"),
        "{}",
        sim.screen()
    );
    sim.key('q');
    assert!(!sim.quit(), "'q' must close filter overlay, not quit");
    assert!(!sim.screen().contains("Filter · ↑/↓ Enter"));

    sim.key('f').key('2');
    let screen = sim.screen();
    assert!(screen.contains("Missing from Local"), "{screen}");
    assert!(screen.contains("1 of 2"), "{screen}");
    assert!(screen.contains("Piranesi"), "{screen}");

    // Help overlay: scroll and close with '?'.
    sim.key('?');
    assert!(
        sim.screen().contains("Help · ↑/↓ scroll"),
        "{}",
        sim.screen()
    );
    sim.key(KeyCode::Down);
    assert!(sim.screen().contains("Space"), "{}", sim.screen());
    sim.key('q');
    assert!(!sim.quit(), "'q' must close help overlay, not quit");
    assert!(!sim.screen().contains("Help · ↑/↓ scroll"));

    // History overlay: shows newest entry first, both ok and failed.
    sim.key('h');
    let screen = sim.screen();
    assert!(screen.contains("Copied lately"), "{screen}");
    assert!(screen.contains("2024-02-29"), "{screen}");
    assert!(screen.contains("failed: disk full"), "{screen}");
    assert!(screen.contains("copied"), "{screen}");
    sim.key(KeyCode::Esc);
    assert!(!sim.screen().contains("Copied lately"));
    assert!(!sim.quit());
}

#[test]
fn narrow_terminal_and_refresh_error_recovery() {
    let fx = Fixture::new();
    fx.books.file("dune.epub", epub("Dune", "Frank Herbert"));

    // Narrow terminal renders catalog and overlays without panicking.
    let mut narrow = fx.start(30, 14);
    assert!(narrow.screen().contains("Crossload"), "{}", narrow.screen());
    narrow.key('f');
    assert!(narrow.screen().contains("Filter"), "{}", narrow.screen());
    narrow.key(KeyCode::Esc);
    narrow.key('?');
    assert!(narrow.screen().contains("Help"), "{}", narrow.screen());

    // Refresh failure shows error and 'r' retries cleanly.
    struct FlakyHost {
        fail: AtomicBool,
        inner: CatalogHost,
    }
    impl crossload_ui::Commands for FlakyHost {
        fn catalog_refresh(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            if self.fail.swap(false, Ordering::SeqCst) {
                Err("simulated scan failure".to_string())
            } else {
                self.inner.catalog_refresh(arg, cancel)
            }
        }
        fn catalog_page(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            self.inner.catalog_page(arg, cancel)
        }
        fn history_read(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            self.inner.history_read(arg, cancel)
        }
        fn books_plan(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            self.inner.books_plan(arg, cancel)
        }
        fn books_copy(&self, arg: &str, job: &Job) -> Result<String, String> {
            self.inner.books_copy(arg, job)
        }
        fn books_copies(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            self.inner.books_copies(arg, cancel)
        }
        fn books_remove(&self, arg: &str, job: &Job) -> Result<String, String> {
            self.inner.books_remove(arg, job)
        }
        fn books_edit_open(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            self.inner.books_edit_open(arg, cancel)
        }
        fn books_edit_save(&self, arg: &str, cancel: &Cancel) -> Result<String, String> {
            self.inner.books_edit_save(arg, cancel)
        }
    }
    let host = FlakyHost {
        fail: AtomicBool::new(true),
        inner: CatalogHost::new(fx.library()),
    };
    let app = crossload_ui::init(fx.clock.clone()).with_commands(host);
    let mut sim = Sim::new(app, fx.clock.clone(), 90, 24);
    assert!(
        sim.screen().contains("simulated scan failure"),
        "{}",
        sim.screen()
    );
    sim.key('r');
    assert!(sim.screen().contains("Library ready."), "{}", sim.screen());
    assert!(sim.screen().contains("Dune"), "{}", sim.screen());
}

#[test]
fn app_gives_back_what_it_allocates() {
    let fx = Fixture::new();
    fx.books.file("dune.epub", epub("Dune", "Frank Herbert"));
    let mut sim = fx.start(90, 24);
    let warm = punk_tui::thread_live_bytes();
    for _ in 0..20 {
        sim.key('f').key(KeyCode::Esc);
        sim.key('?').key(KeyCode::Esc);
        sim.key('h').key(KeyCode::Esc);
        sim.key(' ');
    }
    let after = punk_tui::thread_live_bytes();
    assert!(
        after <= warm + 64 * 1024,
        "live bytes grew too much: warm={warm}, after={after}"
    );
}

#[test]
fn huge_series_and_path_stay_bounded_without_leaking_raw_paths() {
    let fx = Fixture::new();
    // Over 100 KiB series name mixing ASCII and combining acute accents.
    let huge_series = "e\u{0301}".repeat(35_000);
    assert!(huge_series.len() > 100 * 1024);
    fx.books.file(
        "sub/huge.epub",
        epub_with_series("Long Series Book", "Author", Some((&huge_series, "2"))),
    );

    let host = CatalogHost::new(fx.library());
    let cancel = Cancel::default();
    let refresh_json = host.catalog_refresh("{}", &cancel).expect("refresh ok");
    let refresh: serde_json::Value = serde_json::from_str(&refresh_json).unwrap();
    let generation = refresh["generation"].as_u64().unwrap();
    assert_eq!(refresh["total"].as_u64(), Some(1));

    let page_req = serde_json::json!({ "generation": generation, "from": 0 }).to_string();
    let page_json = host.catalog_page(&page_req, &cancel).expect("page ok");
    assert!(
        page_json.len() < 16 * 1024,
        "reply must stay far below 64 KiB cap, got {} bytes",
        page_json.len()
    );
    assert!(
        !page_json.contains("/books"),
        "raw root path must not cross command boundary: {page_json}"
    );
    let page: serde_json::Value = serde_json::from_str(&page_json).unwrap();
    let book = &page["books"][0];
    assert_eq!(book["pathLabel"].as_str(), Some("sub/huge.epub"));
    assert!(book.get("preferredPath").is_none());
    let series = book["series"].as_str().unwrap();
    let series_key = book["seriesKey"].as_str().unwrap();
    assert!(
        series.len() <= 300,
        "series exceeded byte bound: {} bytes",
        series.len()
    );
    assert!(
        series_key.len() <= 300,
        "seriesKey exceeded byte bound: {} bytes",
        series_key.len()
    );

    // The full Sim UI loads the book cleanly with no BadReply error.
    let sim = fx.start(90, 24);
    let screen = sim.screen();
    assert!(screen.contains("Library ready."), "{screen}");
    assert!(screen.contains("Long Series Book"), "{screen}");
    assert!(screen.contains("sub/huge.epub"), "{screen}");
    assert!(!screen.contains("/books/"), "{screen}");
}

#[test]
fn copies_single_book_to_card_verifies_and_records_history() {
    let fx = Fixture::new();
    fx.books.file("dune.epub", epub("Dune", "Frank Herbert"));
    let mut sim = fx.start(90, 24);
    assert!(sim.screen().contains("Dune"));

    sim.key(KeyCode::Enter).key('3');
    let screen = sim.screen();
    assert!(
        screen.contains("Copied to /card/Frank Herbert/Dune.epub (verified)"),
        "{screen}"
    );
    assert!(screen.contains("CrossPoint 1"), "{screen}");
    assert!(fx.card.read("Frank Herbert/Dune.epub").is_some());

    let history = String::from_utf8(fx.state.read(history::FILE).unwrap()).unwrap();
    assert!(history.contains("\"title\":\"Dune\""), "{history}");
    assert!(history.contains("\"ok\":true"), "{history}");
}

#[test]
fn copies_marked_books_serially_to_card() {
    let fx = Fixture::new();
    for (title, author) in [("A", "One"), ("B", "Two"), ("C", "Three")] {
        fx.books.file(&format!("{title}.epub"), epub(title, author));
    }
    let mut sim = fx.start(90, 24);
    sim.key('a').key(KeyCode::Enter).key('3');
    let screen = sim.screen();
    assert!(
        screen.contains("Copied 3 of 3 books to CrossPoint"),
        "{screen}"
    );
    assert!(!screen.contains("marked"), "{screen}");
    for (title, author) in [("A", "One"), ("B", "Two"), ("C", "Three")] {
        assert!(fx.card.read(&format!("{author}/{title}.epub")).is_some());
    }
    let history = String::from_utf8(fx.state.read(history::FILE).unwrap()).unwrap();
    let order: Vec<_> = history
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap()["title"].clone())
        .collect();
    assert_eq!(order, ["A", "B", "C"]);
}

#[test]
fn full_card_shows_free_space_and_refuses_copy() {
    let fx = Fixture::new();
    fx.books.file("dune.epub", epub("Dune", "Frank Herbert"));
    fx.card.space(10);
    let mut sim = fx.start(90, 24);

    sim.key(KeyCode::Enter);
    let screen = sim.screen();
    assert!(screen.contains("10 B free"), "{screen}");

    sim.key('3');
    let screen = sim.screen();
    assert!(screen.contains("Not enough free space"), "{screen}");
    assert!(fx.card.read("Frank Herbert/Dune.epub").is_none());
}

#[test]
fn poor_pdf_asks_before_converting_and_respects_refusal_and_yes() {
    let fx = Fixture::new();
    let pdf_bytes = poor_pdf();
    fx.books.file("columns.pdf", pdf_bytes.clone());

    // Direct host-side check: books.copy refuses unconfirmed poor PDF.
    let host = CatalogHost::new(fx.library());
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
    let pdf_id = page["books"][0]["id"].as_str().unwrap();
    let unconfirmed_req = serde_json::json!({
        "generation": generation,
        "ids": [pdf_id],
        "target": "crossPoint",
        "confirmPoor": false,
    })
    .to_string();
    let refused = host.books_copy(&unconfirmed_req, &Job::new(&cancel, &|_| {}));
    assert!(
        refused.is_err(),
        "host must refuse unconfirmed poor PDF copy"
    );

    let mut sim = fx.start(120, 24);
    sim.key(KeyCode::Enter);
    assert!(sim.screen().contains("converts poorly"), "{}", sim.screen());

    sim.key('3');
    assert!(sim.screen().contains("Convert?"), "{}", sim.screen());

    // Cancelling writes nothing.
    sim.key(KeyCode::Esc);
    assert!(!sim.screen().contains("Convert?"), "{}", sim.screen());
    assert!(
        fx.card.list(&RelPath::root()).unwrap().is_empty(),
        "nothing written after Esc"
    );

    // Confirming with 'y' converts and copies EPUB to card while keeping the PDF locally.
    sim.key('3').key('y');
    let screen = sim.screen();
    assert!(screen.contains("verified"), "{screen}");
    assert_eq!(fx.books.read("columns.pdf").unwrap(), pdf_bytes);
    let on_card = fx.card.list(&RelPath::root()).unwrap();
    assert!(!on_card.is_empty(), "expected converted EPUB on card");
}

#[test]
fn acsm_request_is_listed_and_fulfilled_into_import_folder() {
    let fx = Fixture::new();
    let acsm_bytes = b"<fulfillmentToken xmlns='http://ns.adobe.com/adept'/>".to_vec();
    fx.books.file("loan.acsm", acsm_bytes.clone());
    fx.adept
        .activated()
        .book(&acsm_bytes, &epub("Borrowed", "Lender"));

    let mut sim = fx.start(90, 24);
    assert!(sim.screen().contains("loan.acsm"), "{}", sim.screen());

    // Deleting an ACSM request is refused cleanly.
    sim.key('d');
    assert!(
        sim.screen()
            .contains("An import request has no copies to delete."),
        "{}",
        sim.screen()
    );

    // Fulfilling imports into import/ and archives beside the request.
    sim.key(KeyCode::End).key(KeyCode::Enter).key('1');
    let screen = sim.screen();
    assert!(screen.contains("Imported"), "{screen}");
    assert_eq!(fx.adept.fulfilled(), std::slice::from_ref(&acsm_bytes));
    let imported = fx.import.list(&RelPath::root()).unwrap();
    assert_eq!(imported.len(), 1);
    assert!(
        imported[0].name.starts_with("Borrowed ["),
        "{}",
        imported[0].name
    );
    assert_eq!(fx.books.read("loan.acsm").unwrap(), acsm_bytes);
    assert_eq!(fx.books.read("archive/loan.acsm").unwrap(), acsm_bytes);
    // Auto-refresh drops the spent ACSM request.
    assert!(!screen.contains("loan.acsm"), "{screen}");
}

#[test]
fn only_card_copy_can_be_deleted_and_only_after_y() {
    // Part 1: sole copy on card cannot be deleted.
    let solo = Fixture::new();
    solo.card
        .file("Author/Only.epub", epub("Only Copy", "Author"));
    let mut sim = solo.start(90, 24);
    sim.key('d');
    assert!(sim.screen().contains("only copy"), "{}", sim.screen());
    sim.key('1');
    assert!(
        sim.screen().contains("This is the only copy"),
        "{}",
        sim.screen()
    );
    assert!(solo.card.read("Author/Only.epub").is_some());

    // Part 2: Local + Card copies.
    let fx = Fixture::new();
    let book_bytes = epub("Book", "Author");
    fx.books.file("book.epub", book_bytes.clone());
    fx.card.file("Author/Book.epub", book_bytes);

    // Host-side check: books.copies never leaks raw roots, and books.remove rejects non-card/stale.
    let host = CatalogHost::new(fx.library());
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
    let book_id = page["books"][0]["id"].as_str().unwrap();
    let copies_json = host
        .books_copies(
            &serde_json::json!({ "generation": generation, "id": book_id }).to_string(),
            &cancel,
        )
        .unwrap();
    assert!(!copies_json.contains("/books"), "{copies_json}");
    assert!(!copies_json.contains("/card"), "{copies_json}");
    let copies: serde_json::Value = serde_json::from_str(&copies_json).unwrap();
    let local_copy_id = copies["copies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["place"].as_str() == Some("Local"))
        .unwrap()["copyId"]
        .as_str()
        .unwrap();
    let card_copy_id = copies["copies"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["place"].as_str() == Some("CrossPoint"))
        .unwrap()["copyId"]
        .as_str()
        .unwrap();
    let noop_job = Job::new(&cancel, &|_| {});
    assert!(
        host.books_remove(
            &serde_json::json!({
                "generation": generation,
                "id": book_id,
                "copyId": local_copy_id,
            })
            .to_string(),
            &noop_job,
        )
        .is_err(),
        "host must refuse deleting Local copy"
    );
    assert!(
        host.books_remove(
            &serde_json::json!({
                "generation": generation + 99,
                "id": book_id,
                "copyId": card_copy_id,
            })
            .to_string(),
            &noop_job,
        )
        .is_err(),
        "host must refuse stale generation"
    );

    // Sim UI checks.
    let mut sim = fx.start(90, 24);
    sim.key('d');
    assert!(sim.screen().contains("add only"), "{}", sim.screen());

    // Local copy is index 1 (key '1') or CrossPoint is index 2 depending on copy order.
    let local_key = copies["copies"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c["place"].as_str() == Some("Local"))
        .unwrap()
        + 1;
    let card_key = copies["copies"]
        .as_array()
        .unwrap()
        .iter()
        .position(|c| c["place"].as_str() == Some("CrossPoint"))
        .unwrap()
        + 1;
    let local_ch = char::from_digit(local_key as u32, 10).unwrap();
    let card_ch = char::from_digit(card_key as u32, 10).unwrap();

    sim.key(local_ch);
    assert!(
        sim.screen().contains("only adds books to Local"),
        "{}",
        sim.screen()
    );
    assert!(fx.books.read("book.epub").is_some());

    // Selecting card copy asks for confirmation; 'n' refuses and deletes nothing.
    sim.key(card_ch);
    assert!(
        sim.screen().contains("Delete this CrossPoint copy?"),
        "{}",
        sim.screen()
    );
    assert!(fx.card.read("Author/Book.epub").is_some());
    sim.key('n');
    assert!(
        sim.screen().contains("Nothing was deleted."),
        "{}",
        sim.screen()
    );
    assert!(fx.card.read("Author/Book.epub").is_some());

    // Only 'y' deletes the card copy, leaving the local copy untouched.
    sim.key(card_ch).key('y');
    let screen = sim.screen();
    assert!(
        screen.contains("Deleted /Author/Book.epub from the reader's card"),
        "{screen}"
    );
    assert!(fx.card.read("Author/Book.epub").is_none());
    assert!(fx.books.read("book.epub").is_some());
}

#[test]
fn edits_local_epub_metadata_into_import_folder_and_validates() {
    // Part 1: ACSM request cannot be edited.
    let acsm_fx = Fixture::new();
    let acsm_bytes = b"<fulfillmentToken xmlns='http://ns.adobe.com/adept'/>".to_vec();
    acsm_fx.books.file("loan.acsm", acsm_bytes);
    let mut sim = acsm_fx.start(90, 24);
    sim.key('e');
    assert!(
        sim.screen()
            .contains("Only a book's own metadata can be corrected."),
        "{}",
        sim.screen()
    );

    // Part 2: Card-only EPUB cannot be edited.
    let remote_fx = Fixture::new();
    remote_fx
        .card
        .file("Author/Remote.epub", epub("Remote", "Author"));
    let mut sim = remote_fx.start(90, 24);
    sim.key('e');
    assert!(
        sim.screen()
            .contains("Only a local EPUB can be corrected; copy it here first."),
        "{}",
        sim.screen()
    );

    // Part 3: Local EPUB validation (host + UI) and save into import/.
    let fx = Fixture::new();
    let original = epub("Dune", "Frank Herbert");
    fx.books.file("dune.epub", original.clone());

    let host = CatalogHost::new(fx.library());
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
    let book_id = page["books"][0]["id"].as_str().unwrap();

    // Host refuses stale generation, unchanged fields, empty title, and non-finite index.
    let draft_json = host
        .books_edit_open(
            &serde_json::json!({ "generation": generation, "id": book_id }).to_string(),
            &cancel,
        )
        .unwrap();
    assert!(!draft_json.contains("/books"), "{draft_json}");
    assert!(
        host.books_edit_save(
            &serde_json::json!({
                "generation": generation + 1,
                "id": book_id,
                "title": "Dune Revised",
                "author": "Frank Herbert",
                "series": "",
                "seriesIndex": "",
            })
            .to_string(),
            &cancel,
        )
        .is_err()
    );
    assert!(
        host.books_edit_save(
            &serde_json::json!({
                "generation": generation,
                "id": book_id,
                "title": "Dune",
                "author": "Frank Herbert",
                "series": "",
                "seriesIndex": "",
            })
            .to_string(),
            &cancel,
        )
        .unwrap_err()
        .contains("Nothing was changed.")
    );
    assert!(
        host.books_edit_save(
            &serde_json::json!({
                "generation": generation,
                "id": book_id,
                "title": "   ",
                "author": "Frank Herbert",
                "series": "",
                "seriesIndex": "",
            })
            .to_string(),
            &cancel,
        )
        .unwrap_err()
        .contains("A book needs a title.")
    );
    assert!(
        host.books_edit_save(
            &serde_json::json!({
                "generation": generation,
                "id": book_id,
                "title": "Dune Revised",
                "author": "Frank Herbert",
                "series": "Chronicles",
                "seriesIndex": "NaN",
            })
            .to_string(),
            &cancel,
        )
        .unwrap_err()
        .contains("number")
    );

    // Sim UI: verify toolbar spacing fix, validation error stays open, and Ctrl+S writes import/.
    let mut sim = fx.start(100, 24);
    assert!(
        sim.screen().contains("All books 1 of 1"),
        "{}",
        sim.screen()
    );
    sim.key('e');
    assert!(sim.screen().contains("Correct · Dune"), "{}", sim.screen());

    // Edit title, author, series, and enter invalid position.
    sim.key(ambit_tui::Key::ctrl('u'))
        .keys("Dune Revised")
        .key(KeyCode::Down)
        .key(ambit_tui::Key::ctrl('u'))
        .keys("F. Herbert")
        .key(KeyCode::Down)
        .keys("Chronicles")
        .key(KeyCode::Down)
        .keys("bad")
        .key(ambit_tui::Key::ctrl('s'));
    let screen = sim.screen();
    assert!(
        screen.contains("A position in a series has to be a number."),
        "{screen}"
    );
    assert!(fx.import.read("dune.epub").is_none());

    // Fix position and save with Ctrl+S.
    sim.key(ambit_tui::Key::ctrl('u'))
        .keys("2")
        .key(ambit_tui::Key::ctrl('s'));
    let screen = sim.screen();
    assert!(
        screen.contains("Saved the corrected book as import/dune.epub"),
        "{screen}"
    );
    assert!(!screen.contains("/import/"), "{screen}");
    assert!(!screen.contains("/books/"), "{screen}");
    assert!(screen.contains("Dune Revised"), "{screen}");
    assert!(screen.contains("Chronicles #2"), "{screen}");

    // Original in books/ is untouched; corrected copy in import/ has updated metadata.
    assert_eq!(fx.books.read("dune.epub").unwrap(), original);
    let corrected_bytes = fx.import.read("dune.epub").expect("corrected epub written");
    let meta = crossload::epub::metadata_from(&corrected_bytes)
        .unwrap()
        .unwrap();
    assert_eq!(meta.title.as_deref(), Some("Dune Revised"));
    assert_eq!(meta.author.as_str(), "F. Herbert");
    assert_eq!(meta.series.as_deref(), Some("Chronicles"));
    assert_eq!(meta.series_index, Some(2.0));
}

#[test]
fn editing_long_fields_preserves_full_text_and_refuses_oversized_values() {
    let long_author = "Firstname Lastname, Second Author, Third Author, Fourth Author";
    assert!(long_author.len() > 48);

    // Subtest 1: editing only the title preserves the full >48-column author.
    let fx = Fixture::new();
    fx.books
        .file("long.epub", epub("Long Author Book", long_author));
    let mut sim = fx.start(100, 24);
    sim.key('e')
        .key(ambit_tui::Key::ctrl('u'))
        .keys("Long Author Book Revised")
        .key(ambit_tui::Key::ctrl('s'));
    let screen = sim.screen();
    assert!(
        screen.contains("Saved the corrected book as import/long.epub"),
        "{screen}"
    );
    let corrected = fx.import.read("long.epub").expect("corrected epub written");
    let meta = crossload::epub::metadata_from(&corrected).unwrap().unwrap();
    assert_eq!(meta.title.as_deref(), Some("Long Author Book Revised"));
    assert_eq!(meta.author.as_str(), long_author);
    assert!(!meta.author.contains('…'));

    // Subtest 2: editing the long author writes the full edited value with no ellipsis.
    let fx2 = Fixture::new();
    fx2.books
        .file("long.epub", epub("Long Author Book", long_author));
    let edited_author = "Firstname Lastname, Second Author, Third Author, Fifth Author";
    let mut sim2 = fx2.start(100, 24);
    sim2.key('e')
        .key(KeyCode::Down)
        .key(ambit_tui::Key::ctrl('u'))
        .keys(edited_author)
        .key(ambit_tui::Key::ctrl('s'));
    let screen2 = sim2.screen();
    assert!(
        screen2.contains("Saved the corrected book as import/long.epub"),
        "{screen2}"
    );
    let corrected2 = fx2
        .import
        .read("long.epub")
        .expect("corrected epub written");
    let meta2 = crossload::epub::metadata_from(&corrected2)
        .unwrap()
        .unwrap();
    assert_eq!(meta2.author.as_str(), edited_author);
    assert!(!meta2.author.contains('…'));

    // Subtest 3: oversized (>1 KiB) stored field refuses open; oversized submitted field refuses save.
    let huge_author = "A".repeat(1200);
    let fx3 = Fixture::new();
    fx3.books
        .file("huge.epub", epub("Huge Author", &huge_author));
    let host3 = CatalogHost::new(fx3.library());
    let cancel = Cancel::default();
    let refresh3: serde_json::Value =
        serde_json::from_str(&host3.catalog_refresh("{}", &cancel).unwrap()).unwrap();
    let gen3 = refresh3["generation"].as_u64().unwrap();
    let page3: serde_json::Value = serde_json::from_str(
        &host3
            .catalog_page(
                &serde_json::json!({ "generation": gen3, "from": 0 }).to_string(),
                &cancel,
            )
            .unwrap(),
    )
    .unwrap();
    let id3 = page3["books"][0]["id"].as_str().unwrap();
    let open_err = host3
        .books_edit_open(
            &serde_json::json!({ "generation": gen3, "id": id3 }).to_string(),
            &cancel,
        )
        .unwrap_err();
    assert!(open_err.contains("too long to edit"), "{open_err}");

    let host2 = CatalogHost::new(fx2.library());
    let refresh2: serde_json::Value =
        serde_json::from_str(&host2.catalog_refresh("{}", &cancel).unwrap()).unwrap();
    let gen2 = refresh2["generation"].as_u64().unwrap();
    let page2: serde_json::Value = serde_json::from_str(
        &host2
            .catalog_page(
                &serde_json::json!({ "generation": gen2, "from": 0 }).to_string(),
                &cancel,
            )
            .unwrap(),
    )
    .unwrap();
    let id2 = page2["books"][0]["id"].as_str().unwrap();
    let save_err = host2
        .books_edit_save(
            &serde_json::json!({
                "generation": gen2,
                "id": id2,
                "title": "T".repeat(1200),
                "author": long_author,
                "series": "",
                "seriesIndex": "",
            })
            .to_string(),
            &cancel,
        )
        .unwrap_err();
    assert!(save_err.contains("too long to edit"), "{save_err}");
}
