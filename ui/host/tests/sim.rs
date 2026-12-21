//! Parity tests for crossload's punk-lang read-only catalog TUI (`ui/src/Main.punk`), driven
//! on ambit's deterministic `Sim` terminal against simulated `Library` and `history::Record`.

use std::io::{Cursor, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;

use ambit_caps_dir::RelPath;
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
use punk_tui::{App, Cancel};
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

struct Fixture {
    books: SimDir,
    import: SimDir,
    card: SimDir,
    kobo_dir: SimDir,
    state: SimDir,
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
            clock: SimClock::at(UNIX_EPOCH),
        }
    }

    fn library(&self) -> Library {
        Library {
            settings: Settings::default(),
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
            adept: Arc::new(SimAdept::new()),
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
    // PR 1 is strictly read-only: import folder remains empty.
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
