//! Crossload: one library across this computer, a Kobo and a CrossPoint reader.
//!
//! All authority comes in through [`assemble`], one capability per kind: the folders it may read
//! and add to, the reader's card (the one place it may delete from), the Kobo's mount and database,
//! the reader over Wi-Fi, ACSM fulfilment, its own settings, state and cache folders, the clock
//! and randomness. The command line ([`cli`], on ambit's cli platform) gets its capabilities from
//! its own `init`: only what the user named on it, and the defaults saved for each kind.
#![forbid(
    unsafe_code,
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::print_stdout,
    clippy::print_stderr
)]

pub mod acsm;
pub mod books;
pub mod cache;
pub mod cli;
pub mod config;
pub mod copy;
pub mod crosspoint;
pub mod epub;
pub mod files;
pub mod format;
pub mod history;
pub mod inventory;
pub mod kepub;
pub mod kobo;
pub mod metadata;
pub mod opds;
pub mod pdf;
pub mod prepare;
pub mod profile;
pub mod sync;

use std::sync::Arc;

use ambit_caps::{Clock, Random};
use ambit_caps_dir::{DirModify, DirWrite, RelPath};
use ambit_caps_net::{Http, WebSocket};
use crossload_adobe::Adept;
use crossload_kobo::Kobo;

pub use books::Place;

/// What the interface shows about where things are. Names only: the folders
/// and devices themselves come in as capabilities.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The settings file, for messages.
    pub config: String,
    pub home: Option<String>,
    pub first_run: bool,
    pub browse: String,
    pub output: String,
    pub device: Option<String>,
    pub send_to: Option<String>,
    pub copy_to: Option<String>,
    pub folder: String,
    /// The saved settings, carried through a save of the settings panel.
    pub defaults: config::Defaults,
    /// Kobos the wiring found mounted at launch, for the settings panel.
    pub kobos: Vec<String>,
    /// Which configured places the wiring could open at launch.
    pub opened: Opened,
    /// The settings the command line gave, by option, in the settings panel's order
    /// ([`cli::Tui::given`]): they keep that value after a restart.
    pub given: [Option<&'static str>; 6],
}

/// Which configured places the wiring could open at launch.
#[derive(Clone, Copy, Debug, Default)]
pub struct Opened {
    pub books: bool,
    pub import: bool,
    pub kobo: Option<bool>,
    pub card: Option<bool>,
}

/// Settings from the command line and the settings file. Authority is not in here: that's
/// `assemble`'s other parameters.
pub struct Config {
    /// What the interface shows about each place.
    pub options: Options,
    pub settings: books::Settings,
    /// The reader's address and its base folder, when one is configured.
    pub reader: Option<(String, String)>,
    /// The CrossPoint upload port.
    pub websocket_port: u16,
    /// The settings file's name in the settings folder.
    pub settings_file: String,
    /// Places that were asked for but could not be opened, and why.
    pub unavailable: Vec<(Place, String)>,
}

/// Assembled runtime pieces handed to the punk-lang TUI host.
pub struct Parts {
    pub options: Options,
    pub library: books::Library,
    pub store: Option<config::Store>,
    pub link: crosspoint::Link,
}

/// Assembles [`Parts`] from capabilities and [`Config`], applying the destination, store,
/// cache, and history rules for the punk-lang TUI host.
#[allow(clippy::too_many_arguments)]
pub fn assemble(
    clock: impl Clock,
    random: impl Random,
    books: impl DirWrite,
    import: impl DirWrite,
    kobo: Option<(impl DirWrite, impl Kobo)>,
    card: Option<impl DirModify>,
    reader: impl Http,
    reader_files: impl Http,
    upload: impl WebSocket,
    adept: impl Adept,
    settings: Option<impl DirModify>,
    state: Option<impl DirModify>,
    cache: Option<impl DirModify>,
    config: Config,
) -> Parts {
    let clock: Arc<dyn Clock> = Arc::new(clock);
    let options = config.options;
    let link = crosspoint::Link {
        control: Arc::new(reader),
        files: Arc::new(reader_files),
        upload: Arc::new(upload),
        clock: clock.clone(),
        random: Arc::new(random),
        websocket_port: config.websocket_port,
    };
    let mut unavailable = config.unavailable;
    let destination = match (card, &config.reader) {
        (Some(card), _) => Some(inventory::Destination::Card(inventory::Card {
            dir: Arc::new(card),
            display: options.copy_to.clone().unwrap_or_default(),
        })),
        (None, Some((address, folder))) => match crosspoint::Address::parse(address, folder) {
            Ok(address) => Some(inventory::Destination::Reader(crosspoint::Reader::new(
                address,
                link.clone(),
            ))),
            Err(e) => {
                unavailable.push((Place::CrossPoint, format!("{e:#}")));
                None
            }
        },
        (None, None) => None,
    };
    let store = settings.and_then(|dir| {
        Some(config::Store {
            dir: Arc::new(dir),
            file: RelPath::parse(&config.settings_file).ok()?,
            display: options.config.clone(),
            home: options.home.clone(),
        })
    });
    let library = books::Library {
        settings: config.settings,
        books: books::Folder {
            dir: Arc::new(books),
            display: options.browse.clone(),
        },
        import: books::Folder {
            dir: Arc::new(import),
            display: options.output.clone(),
        },
        kobo: kobo.map(|(dir, db)| kobo::Device {
            dir: Arc::new(dir),
            db: Arc::new(db),
            display: options.device.clone().unwrap_or_default(),
        }),
        reader: destination,
        adept: Arc::new(adept),
        cache: cache.map(|dir| cache::Store {
            dir: Arc::new(dir),
            file: RelPath::new([cache::FILE]).expect("a plain name"),
        }),
        history: state.map(|dir| history::Record {
            dir: Arc::new(dir),
            file: RelPath::new([history::FILE]).expect("a plain name"),
        }),
        clock,
        unavailable,
    };
    Parts {
        options,
        library,
        store,
        link,
    }
}
