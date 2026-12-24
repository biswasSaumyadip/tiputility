use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use eframe::egui::{
    self, Align, CentralPanel, ComboBox, CornerRadius, Frame, Id, Label, Layout, Margin, Modal,
    RichText, ScrollArea, Sense, SidePanel, TextEdit, TextureHandle, TopBottomPanel, Ui, UiBuilder,
};

use crate::apps::{self, AppLeftoverState, AppsState, InstalledApp};
use crate::browser;
use crate::dupes::{self, DupeGroup, DupeState};
use crate::perf::{self, PowerPlan};
use crate::permissions::{self, PermissionItem, PermissionState};
use crate::privacy::{self, PrivacyState};
use crate::services::{self, ServiceItem, ServiceState};
use crate::explorer::{self, IndexState};
use crate::history::{self, Entry, Status};
use crate::job::{run_job, run_undo, Confirm, Options};
use crate::locks::{self, LockHolder, LockState};
use crate::model::{human, lock, Action, DriveInfo, JobState, Level, Risk, ScanState, Section, Suggestion};
use crate::retarget::cache_variable;
use crate::scan::{file_item, folder_item, run_scan};
use crate::schedule::{self, Settings};
use crate::startup::{self, StartupItem};
use crate::devices::{self, DeviceItem, DeviceState};
use crate::optional::{self, FeatureItem, FeatureState};
use crate::reliability::{self, ReliabilityItem, ReliabilityState};
use crate::telemetry::{self, TelemetryItem, TelemetryState};
use crate::theme::{self, bar, card, cell, palette, strong};
use crate::winutil::{can_modify, drive_root, is_admin, list_drives, shell_open};

const LOW_SPACE: u64 = 15 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Clean,
    Dupes,
    Explore,
    Apps,
    Startup,
    Recover,
    Watch,
    Locks,
    PrivacyBrowser,
    PrivacyTraces,
    PrivacyPermissions,
    PrivacyTelemetry,
    PrivacyDevices,
    OptionalFeatures,
    Reliability,
    Services,
    Power,
    History,
    Settings,
}

const PAGES: [(Page, &str); 20] = [
    (Page::Overview, "Overview"),
    (Page::Clean, "Clean up"),
    (Page::Dupes, "Duplicates"),
    (Page::Explore, "Space explorer"),
    (Page::Apps, "Installed apps"),
    (Page::Startup, "Startup"),
    (Page::Recover, "Recover"),
    (Page::Watch, "Watch"),
    (Page::Locks, "Locks"),
    (Page::PrivacyBrowser, "Browser privacy"),
    (Page::PrivacyTraces, "Traces"),
    (Page::PrivacyPermissions, "Permissions"),
    (Page::PrivacyTelemetry, "Telemetry"),
    (Page::PrivacyDevices, "Wi-Fi and USB"),
    (Page::OptionalFeatures, "Optional features"),
    (Page::Reliability, "Reliability"),
    (Page::Services, "Services"),
    (Page::Power, "Power and appearance"),
    (Page::History, "History"),
    (Page::Settings, "Settings"),
];

struct NavGroup {
    label: &'static str,
    pages: &'static [(Page, &'static str)],
}

const NAV: [NavGroup; 6] = [
    NavGroup { label: "", pages: &[(Page::Overview, "Overview")] },
    NavGroup {
        label: "Storage",
        pages: &[
            (Page::Clean, "Clean up"),
            (Page::Recover, "Recover"),
            (Page::Dupes, "Duplicates"),
            (Page::Explore, "Space explorer"),
            (Page::Watch, "Watch"),
            (Page::Locks, "Locks"),
        ],
    },
    NavGroup { label: "", pages: &[(Page::Apps, "Installed apps")] },
    NavGroup {
        label: "Privacy",
        pages: &[
            (Page::PrivacyBrowser, "Browser"),
            (Page::PrivacyTraces, "Traces"),
            (Page::PrivacyPermissions, "Permissions"),
            (Page::PrivacyTelemetry, "Telemetry"),
            (Page::PrivacyDevices, "Wi-Fi and USB"),
        ],
    },
    NavGroup {
        label: "Performance",
        pages: &[
            (Page::Startup, "Startup"),
            (Page::Services, "Services"),
            (Page::Power, "Power and appearance"),
        ],
    },
    NavGroup {
        label: "System",
        pages: &[
            (Page::Reliability, "Reliability"),
            (Page::OptionalFeatures, "Optional features"),
            (Page::History, "History"),
            (Page::Settings, "Settings"),
        ],
    },
];

impl Page {
    pub fn parse(name: &str) -> Option<Self> {
        PAGES.iter().find(|(_, label)| label.eq_ignore_ascii_case(name)).map(|(p, _)| *p)
    }

    fn group(self) -> Option<&'static str> {
        NAV.iter().find(|g| g.pages.iter().any(|(p, _)| *p == self)).map(|g| g.label).filter(|l| !l.is_empty())
    }

    fn icon(self) -> char {
        match self {
            Self::Overview => '\u{E80F}',
            Self::Clean => '\u{E74D}',
            Self::Dupes => '\u{E8C8}',
            Self::Explore => '\u{E8B7}',
            Self::Apps => '\u{E71D}',
            Self::Startup => '\u{E7E8}',
            Self::Recover => '\u{E777}',
            Self::Watch => '\u{E890}',
            Self::Locks => '\u{E72E}',
            Self::PrivacyBrowser => '\u{E774}',
            Self::PrivacyTraces => '\u{E81C}',
            Self::PrivacyPermissions => '\u{E8D7}',
            Self::PrivacyTelemetry => '\u{E9D9}',
            Self::PrivacyDevices => '\u{E701}',
            Self::OptionalFeatures => '\u{E7B8}',
            Self::Reliability => '\u{E95E}',
            Self::Services => '\u{E90F}',
            Self::Power => '\u{E945}',
            Self::History => '\u{E81C}',
            Self::Settings => '\u{E713}',
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppSort {
    Size,
    Name,
    Date,
}

struct AppIconJob {
    key: String,
    display: String,
    uninstall: String,
    location: Option<PathBuf>,
}

fn start_icon_worker() -> (Sender<AppIconJob>, Receiver<(String, Option<crate::icon::RgbaIcon>)>) {
    let (icon_tx, job_rx) = mpsc::channel::<AppIconJob>();
    let (done_tx, icon_rx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok(job) = job_rx.recv() {
            let icon = crate::icon::from_app(&job.display, &job.uninstall, job.location.as_deref());
            let _ = done_tx.send((job.key, icon));
        }
    });
    (icon_tx, icon_rx)
}

fn app_on_drive(app: &InstalledApp, source: char) -> bool {
    if app.folder_present {
        app.drive == Some(source)
    } else if let Some(letter) = app.drive {
        app.broken.is_some() || letter == source
    } else {
        source == 'C' || app.broken.is_some()
    }
}

pub struct App {
    page: Page,
    admin: bool,
    drives: Vec<DriveInfo>,
    disk_health: Vec<crate::smart::DiskHealth>,
    source: char,
    dest: Option<char>,
    scan_gen: u64,
    index_gen: u64,
    link: bool,
    redirect_caches: bool,

    scan: Arc<Mutex<ScanState>>,
    items: Vec<Suggestion>,

    index: Arc<Mutex<IndexState>>,
    dir: PathBuf,
    rows: Vec<explorer::Row>,
    rows_for: Option<PathBuf>,
    search_text: String,
    search_hits: Vec<crate::search::Hit>,
    search_scan: Arc<Mutex<crate::search::SearchState>>,
    search_gen: u64,

    apps: Arc<Mutex<AppsState>>,
    apps_view: Vec<InstalledApp>,
    apps_view_key: Option<(u64, String, AppSort, bool, char)>,
    app_sort: AppSort,
    app_search: String,
    removing: Option<InstalledApp>,
    listing_pending: Option<InstalledApp>,
    app_broken_only: bool,
    app_orphans: bool,
    last_uninstalled: Option<InstalledApp>,
    app_leftovers: Vec<Suggestion>,
    app_leftover_scan: Arc<Mutex<AppLeftoverState>>,
    app_leftover_gen: u64,
    app_leftover_scanned: bool,

    pending: Vec<Suggestion>,
    acknowledged: bool,

    job: Arc<Mutex<JobState>>,
    job_open: bool,
    job_was_running: bool,

    history: Result<Vec<Entry>, String>,
    undoing: Option<Entry>,
    notice: Option<String>,

    dupes: Arc<Mutex<DupeState>>,
    dupe_gen: u64,
    dupe_groups: Vec<DupeGroup>,
    dupe_extra: String,

    startup: Vec<StartupItem>,
    startup_scan: Arc<Mutex<startup::StartupState>>,
    startup_gen: u64,
    startup_loaded: bool,
    startup_pending: Option<(StartupItem, bool)>,
    startup_filter: startup::StartupGroupFilter,

    settings: Settings,
    recover: Vec<Suggestion>,
    recover_scan: Arc<Mutex<crate::recover::RecoverState>>,
    recover_gen: u64,
    recover_kind: crate::recover::FileKind,
    watch_growth: Vec<crate::watch::Growth>,
    drive_growth: Vec<crate::watch::Growth>,
    drive_snap_gen: u64,
    watch_leftovers: Vec<Suggestion>,
    leftover_scan: Arc<Mutex<crate::watch::LeftoverState>>,
    leftover_gen: u64,
    watch_loaded: bool,
    interrupted: Vec<crate::repair::Interrupted>,
    repair_pending: Option<(crate::repair::Interrupted, bool)>,
    exclude_text: String,
    low_warned: bool,
    last_space_check: std::time::Instant,
    nav_open: [bool; 6],
    nav_page: Page,
    privacy: Vec<Suggestion>,
    privacy_scan: Arc<Mutex<PrivacyState>>,
    privacy_gen: u64,
    privacy_for: Option<Page>,
    services: Vec<ServiceItem>,
    service_scan: Arc<Mutex<ServiceState>>,
    service_gen: u64,
    service_loaded: bool,
    service_pending: Option<(ServiceItem, bool)>,
    service_search: String,
    power_plans: Vec<PowerPlan>,
    icons: HashMap<String, Option<TextureHandle>>,
    icon_tx: Sender<AppIconJob>,
    icon_rx: Receiver<(String, Option<crate::icon::RgbaIcon>)>,
    icon_pending: HashSet<String>,
    lock_path: String,
    lock_holders: Vec<LockHolder>,
    lock_scan: Arc<Mutex<LockState>>,
    lock_gen: u64,
    lock_truncated: bool,
    lock_error: Option<String>,
    lock_pending: Option<LockHolder>,
    permissions: Vec<PermissionItem>,
    permission_scan: Arc<Mutex<PermissionState>>,
    permission_gen: u64,
    permission_loaded: bool,
    permission_pending: Option<(PermissionItem, permissions::Access)>,
    permission_search: String,
    telemetry: Vec<TelemetryItem>,
    telemetry_scan: Arc<Mutex<TelemetryState>>,
    telemetry_gen: u64,
    telemetry_loaded: bool,
    telemetry_pending: Option<(TelemetryItem, bool)>,
    devices: Vec<DeviceItem>,
    device_scan: Arc<Mutex<DeviceState>>,
    device_gen: u64,
    device_loaded: bool,
    device_pending: Option<DeviceItem>,
    device_search: String,
    features: Vec<FeatureItem>,
    feature_scan: Arc<Mutex<FeatureState>>,
    feature_gen: u64,
    feature_loaded: bool,
    feature_pending: Option<(FeatureItem, bool)>,
    feature_search: String,
    reliability: Vec<ReliabilityItem>,
    reliability_scan: Arc<Mutex<ReliabilityState>>,
    reliability_gen: u64,
    reliability_loaded: bool,
    reliability_search: String,
    nav_reveal: bool,
}

impl App {
    pub fn new(ctx: &egui::Context, page: Page) -> Self {
        theme::install(ctx);
        let (icon_tx, icon_rx) = start_icon_worker();
        let drives = list_drives();
        let source = 'C';
        let dest = drives.iter().filter(|d| d.letter != source).max_by_key(|d| d.free).map(|d| d.letter);
        let app = Self {
            page,
            admin: is_admin(),
            drives: drives.clone(),
            disk_health: drives.iter().map(|d| crate::smart::health(d.letter)).collect(),
            source,
            dest,
            scan_gen: 0,
            index_gen: 0,
            link: true,
            redirect_caches: true,
            scan: Default::default(),
            items: Vec::new(),
            index: Default::default(),
            dir: drive_root(source),
            rows: Vec::new(),
            rows_for: None,
            search_text: String::new(),
            search_hits: Vec::new(),
            search_scan: Default::default(),
            search_gen: 0,
            apps: Default::default(),
            apps_view: Vec::new(),
            apps_view_key: None,
            app_sort: AppSort::Size,
            app_search: String::new(),
            removing: None,
            listing_pending: None,
            app_broken_only: false,
            app_orphans: false,
            last_uninstalled: None,
            app_leftovers: Vec::new(),
            app_leftover_scan: Default::default(),
            app_leftover_gen: 0,
            app_leftover_scanned: false,
            pending: Vec::new(),
            acknowledged: false,
            job: Default::default(),
            job_open: false,
            job_was_running: false,
            history: history::load(),
            undoing: None,
            notice: None,
            dupes: Default::default(),
            dupe_gen: 0,
            dupe_groups: Vec::new(),
            dupe_extra: String::new(),
            startup: Vec::new(),
            startup_scan: Default::default(),
            startup_gen: 0,
            startup_loaded: false,
            startup_pending: None,
            startup_filter: startup::StartupGroupFilter::All,
            settings: schedule::load(),
            recover: Vec::new(),
            recover_scan: Default::default(),
            recover_gen: 0,
            recover_kind: crate::recover::FileKind::Video,
            watch_growth: Vec::new(),
            drive_growth: Vec::new(),
            drive_snap_gen: 0,
            watch_leftovers: Vec::new(),
            leftover_scan: Default::default(),
            leftover_gen: 0,
            watch_loaded: false,
            interrupted: crate::repair::list(),
            repair_pending: None,
            exclude_text: String::new(),
            low_warned: false,
            last_space_check: std::time::Instant::now(),
            nav_open: [true, true, true, true, true, true],
            nav_page: page,
            privacy: Vec::new(),
            privacy_scan: Default::default(),
            privacy_gen: 0,
            privacy_for: None,
            services: Vec::new(),
            service_scan: Default::default(),
            service_gen: 0,
            service_loaded: false,
            service_pending: None,
            service_search: String::new(),
            power_plans: Vec::new(),
            icons: HashMap::new(),
            icon_tx: icon_tx,
            icon_rx: icon_rx,
            icon_pending: HashSet::new(),
            lock_path: String::new(),
            lock_holders: Vec::new(),
            lock_scan: Default::default(),
            lock_gen: 0,
            lock_truncated: false,
            lock_error: None,
            lock_pending: None,
            permissions: Vec::new(),
            permission_scan: Default::default(),
            permission_gen: 0,
            permission_loaded: false,
            permission_pending: None,
            permission_search: String::new(),
            telemetry: Vec::new(),
            telemetry_scan: Default::default(),
            telemetry_gen: 0,
            telemetry_loaded: false,
            telemetry_pending: None,
            devices: Vec::new(),
            device_scan: Default::default(),
            device_gen: 0,
            device_loaded: false,
            device_pending: None,
            device_search: String::new(),
            features: Vec::new(),
            feature_scan: Default::default(),
            feature_gen: 0,
            feature_loaded: false,
            feature_pending: None,
            feature_search: String::new(),
            reliability: Vec::new(),
            reliability_scan: Default::default(),
            reliability_gen: 0,
            reliability_loaded: false,
            reliability_search: String::new(),
            nav_reveal: true,
        };
        let mut app = app;
        app.exclude_text = app.settings.excludes.join("\n");
        app.start_scan();
        app
    }

    fn start_scan(&mut self) {
        self.scan_gen += 1;
        let generation = self.scan_gen;
        let drive = self.source;
        *lock(&self.scan) = ScanState {
            running: true,
            generation,
            stage: "Starting".into(),
            ..Default::default()
        };
        let state = self.scan.clone();
        thread::spawn(move || run_scan(state, drive, generation));
    }

    fn start_dupes(&mut self) {
        self.dupe_gen += 1;
        let generation = self.dupe_gen;
        let drive = self.source;
        let extra = {
            let text = self.dupe_extra.trim();
            (!text.is_empty()).then(|| PathBuf::from(text))
        };
        *lock(&self.dupes) = DupeState { running: true, generation, stage: "Starting".into(), groups: None };
        let state = self.dupes.clone();
        thread::spawn(move || dupes::run_scan(state, drive, extra, generation));
    }

    fn start_recover(&mut self) {
        self.recover_gen += 1;
        let generation = self.recover_gen;
        let drive = self.source;
        let days = self.settings.installer_days;
        let kind = self.recover_kind;
        let excludes = self.settings.excludes.clone();
        *lock(&self.recover_scan) = crate::recover::RecoverState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.recover_scan.clone();
        thread::spawn(move || crate::recover::run_scan(state, drive, days, kind, excludes, generation));
    }

    fn start_leftovers(&mut self) {
        self.leftover_gen += 1;
        let generation = self.leftover_gen;
        *lock(&self.leftover_scan) = crate::watch::LeftoverState {
            running: true,
            generation,
            stage: "Starting".into(),
            leftovers: None,
            interrupted: None,
        };
        let state = self.leftover_scan.clone();
        thread::spawn(move || crate::watch::run_leftovers(state, generation));
    }

    fn start_startup(&mut self) {
        self.startup_gen += 1;
        let generation = self.startup_gen;
        *lock(&self.startup_scan) = startup::StartupState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.startup_scan.clone();
        thread::spawn(move || startup::run_list(state, generation));
    }

    fn start_privacy(&mut self, traces: bool) {
        self.privacy_gen += 1;
        let generation = self.privacy_gen;
        *lock(&self.privacy_scan) = PrivacyState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.privacy_scan.clone();
        thread::spawn(move || privacy::run_scan(state, traces, generation));
    }

    fn start_permissions(&mut self) {
        self.permission_gen += 1;
        let generation = self.permission_gen;
        *lock(&self.permission_scan) = PermissionState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.permission_scan.clone();
        thread::spawn(move || permissions::run_list(state, generation));
    }

    fn start_telemetry(&mut self) {
        self.telemetry_gen += 1;
        let generation = self.telemetry_gen;
        *lock(&self.telemetry_scan) = TelemetryState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.telemetry_scan.clone();
        thread::spawn(move || telemetry::run_list(state, generation));
    }

    fn start_devices(&mut self) {
        self.device_gen += 1;
        let generation = self.device_gen;
        *lock(&self.device_scan) = DeviceState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.device_scan.clone();
        thread::spawn(move || devices::run_list(state, generation));
    }

    fn start_features(&mut self) {
        self.feature_gen += 1;
        let generation = self.feature_gen;
        *lock(&self.feature_scan) = FeatureState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.feature_scan.clone();
        thread::spawn(move || optional::run_list(state, generation));
    }

    fn start_reliability(&mut self) {
        self.reliability_gen += 1;
        let generation = self.reliability_gen;
        *lock(&self.reliability_scan) = ReliabilityState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.reliability_scan.clone();
        thread::spawn(move || reliability::run_list(state, generation));
    }

    fn start_services(&mut self) {
        self.service_gen += 1;
        let generation = self.service_gen;
        *lock(&self.service_scan) = ServiceState {
            running: true,
            generation,
            stage: "Starting".into(),
            result: None,
        };
        let state = self.service_scan.clone();
        thread::spawn(move || services::run_list(state, generation));
    }

    fn start_index(&mut self) {
        self.index_gen += 1;
        let generation = self.index_gen;
        let drive = self.source;
        *lock(&self.index) = IndexState { running: true, generation, ..Default::default() };
        self.rows_for = None;
        let state = self.index.clone();
        thread::spawn(move || explorer::run_index(state, drive_root(drive), generation));
        self.start_search_index();
    }

    fn start_search_index(&mut self) {
        self.search_gen += 1;
        let generation = self.search_gen;
        let drive = self.source;
        *lock(&self.search_scan) = crate::search::SearchState {
            running: true,
            generation,
            stage: "Starting".into(),
            hits: None,
        };
        self.search_hits.clear();
        let state = self.search_scan.clone();
        thread::spawn(move || crate::search::run_index(state, drive, generation));
    }

    fn select_drive(&mut self, letter: char) {
        if self.source == letter || lock(&self.job).running {
            return;
        }
        self.source = letter;
        self.items.clear();
        self.dupe_groups.clear();
        *lock(&self.dupes) = DupeState::default();
        self.recover.clear();
        self.recover_gen += 1;
        *lock(&self.recover_scan) = crate::recover::RecoverState::default();
        self.dir = drive_root(letter);
        self.rows.clear();
        self.rows_for = None;
        *lock(&self.index) = IndexState::default();
        self.search_text.clear();
        self.search_hits.clear();
        *lock(&self.search_scan) = crate::search::SearchState::default();
        if self.dest == Some(letter) {
            self.dest = self
                .drives
                .iter()
                .filter(|d| d.letter != letter)
                .max_by_key(|d| d.free)
                .map(|d| d.letter);
        }
        self.start_scan();
    }

    fn start_lock_scan(&mut self) {
        let path = PathBuf::from(self.lock_path.trim());
        if path.as_os_str().is_empty() {
            self.lock_holders.clear();
            self.lock_error = Some("Enter a file or folder path.".into());
            return;
        }
        self.lock_gen += 1;
        let generation = self.lock_gen;
        self.lock_holders.clear();
        self.lock_error = None;
        self.lock_truncated = false;
        *lock(&self.lock_scan) = LockState {
            running: true,
            generation,
            ..Default::default()
        };
        let state = self.lock_scan.clone();
        thread::spawn(move || locks::run_scan(state, path, generation));
    }

    fn open_locks(&mut self, path: PathBuf) {
        self.lock_path = path.display().to_string();
        self.page = Page::Locks;
        self.start_lock_scan();
    }

    fn start_app_leftovers(&mut self, app: InstalledApp) {
        self.app_leftover_gen += 1;
        let generation = self.app_leftover_gen;
        *lock(&self.app_leftover_scan) = AppLeftoverState {
            running: true,
            generation,
            app_name: app.name.clone(),
            result: None,
        };
        self.last_uninstalled = Some(app.clone());
        self.app_leftovers.clear();
        self.app_leftover_scanned = false;
        let state = self.app_leftover_scan.clone();
        thread::spawn(move || apps::run_leftover_scan(state, app, generation));
    }

    fn start_apps(&self) {
        let mut s = lock(&self.apps);
        if !s.running {
            s.running = true;
            let state = self.apps.clone();
            thread::spawn(move || apps::run_load(state));
        }
    }

    fn app_icon(&mut self, _ctx: &egui::Context, app: &InstalledApp) -> Option<TextureHandle> {
        let key = format!("app:{}:{}", app.name, app.uninstall);
        if let Some(cached) = self.icons.get(&key) {
            return cached.clone();
        }
        if self.icon_pending.insert(key.clone()) {
            let _ = self.icon_tx.send(AppIconJob {
                key,
                display: app.icon.clone(),
                uninstall: app.uninstall.clone(),
                location: app.location.clone(),
            });
        }
        None
    }

    fn texture(&mut self, ctx: &egui::Context, key: &str, load: impl FnOnce() -> Option<crate::icon::RgbaIcon>) -> Option<TextureHandle> {
        if !self.icons.contains_key(key) {
            let handle = load().map(|icon| {
                ctx.load_texture(
                    key,
                    egui::ColorImage::from_rgba_unmultiplied([icon.width, icon.height], &icon.pixels),
                    egui::TextureOptions::LINEAR,
                )
            });
            self.icons.insert(key.to_string(), handle);
        }
        self.icons.get(key).cloned().flatten()
    }

    fn show_icon(ui: &mut Ui, texture: Option<TextureHandle>, fallback: char) {
        if let Some(texture) = texture {
            ui.add(egui::Image::from_texture(&texture).fit_to_exact_size(egui::vec2(20.0, 20.0)));
        } else {
            ui.label(theme::icon(fallback, 14.0));
        }
    }

    fn dest_root(&self) -> Option<PathBuf> {
        self.dest.map(|l| PathBuf::from(format!(r"{l}:\Offloaded-from-C")))
    }

    fn review(&mut self, mut items: Vec<Suggestion>) {
        // A file inside a selected folder is already covered by that folder.
        let folders: Vec<PathBuf> =
            items.iter().filter(|i| i.section == Section::Folder).map(|i| i.path.clone()).collect();
        items.retain(|i| !folders.iter().any(|f| i.path != *f && i.path.starts_with(f)));
        self.acknowledged = false;
        self.pending = items;
    }

    fn launch_job(&mut self) {
        let items = std::mem::take(&mut self.pending);
        let opts = Options {
            dest: self.dest_root(),
            link: self.link,
            redirect_caches: self.redirect_caches,
            dry_run: self.settings.dry_run,
        };
        self.open_job();
        let job = self.job.clone();
        thread::spawn(move || run_job(job, items, opts, Confirm::from_review()));
    }

    fn open_job(&mut self) {
        *lock(&self.job) = JobState { running: true, ..Default::default() };
        self.job_open = true;
        self.job_was_running = true;
    }

    fn poll(&mut self, ctx: &egui::Context) {
        {
            let mut scan = lock(&self.scan);
            if scan.generation == self.scan_gen {
                if let Some(found) = scan.result.take() {
                    let previous = crate::watch::load_snapshot();
                    self.watch_growth = crate::watch::growth(&found, &previous);
                    crate::watch::save_snapshot(&found);
                    self.items = found
                        .into_iter()
                        .filter(|i| !crate::watch::excluded(&i.path, &self.settings.excludes))
                        .collect();
                }
            }
        }
        {
            let mut dupes = lock(&self.dupes);
            if dupes.generation == self.dupe_gen {
                if let Some(found) = dupes.groups.take() {
                    self.dupe_groups = found;
                }
            }
        }
        {
            let mut recover = lock(&self.recover_scan);
            if recover.generation == self.recover_gen {
                if let Some(found) = recover.result.take() {
                    self.recover = found;
                }
            }
        }
        {
            let mut leftovers = lock(&self.leftover_scan);
            if leftovers.generation == self.leftover_gen {
                if let Some(found) = leftovers.leftovers.take() {
                    self.watch_leftovers = found;
                    self.watch_loaded = true;
                }
                if let Some(found) = leftovers.interrupted.take() {
                    self.interrupted = found;
                }
            }
        }
        {
            let index = lock(&self.index);
            if !index.running && index.generation == self.index_gen && self.drive_snap_gen != self.index_gen {
                if let Some(sizes) = index.sizes.clone() {
                    drop(index);
                    let previous = crate::watch::load_drive_snapshot(self.source);
                    self.drive_growth = crate::watch::drive_growth(&sizes, &previous);
                    crate::watch::save_drive_snapshot(self.source, &sizes);
                    self.drive_snap_gen = self.index_gen;
                }
            }
        }
        {
            let mut search = lock(&self.search_scan);
            if search.generation == self.search_gen {
                if let Some(found) = search.hits.take() {
                    self.search_hits = found;
                }
            }
        }
        {
            let mut startup = lock(&self.startup_scan);
            if startup.generation == self.startup_gen {
                if let Some(found) = startup.result.take() {
                    self.startup = found;
                    self.startup_loaded = true;
                }
            }
        }
        {
            let mut privacy = lock(&self.privacy_scan);
            if privacy.generation == self.privacy_gen {
                if let Some(found) = privacy.result.take() {
                    self.privacy = found;
                }
            }
        }
        {
            let mut services = lock(&self.service_scan);
            if services.generation == self.service_gen {
                if let Some(found) = services.result.take() {
                    self.services = found;
                    self.service_loaded = true;
                }
            }
        }
        {
            let mut permissions = lock(&self.permission_scan);
            if permissions.generation == self.permission_gen {
                if let Some(found) = permissions.result.take() {
                    self.permissions = found;
                    self.permission_loaded = true;
                }
            }
        }
        {
            let mut telemetry = lock(&self.telemetry_scan);
            if telemetry.generation == self.telemetry_gen {
                if let Some(found) = telemetry.result.take() {
                    self.telemetry = found;
                    self.telemetry_loaded = true;
                }
            }
        }
        {
            let mut devices = lock(&self.device_scan);
            if devices.generation == self.device_gen {
                if let Some(found) = devices.result.take() {
                    self.devices = found;
                    self.device_loaded = true;
                }
            }
        }
        {
            let mut features = lock(&self.feature_scan);
            if features.generation == self.feature_gen {
                if let Some(found) = features.result.take() {
                    self.features = found;
                    self.feature_loaded = true;
                }
            }
        }
        {
            let mut reliability = lock(&self.reliability_scan);
            if reliability.generation == self.reliability_gen {
                if let Some(found) = reliability.result.take() {
                    self.reliability = found;
                    self.reliability_loaded = true;
                }
            }
        }
        {
            let mut leftovers = lock(&self.app_leftover_scan);
            if leftovers.generation == self.app_leftover_gen {
                if let Some(found) = leftovers.result.take() {
                    self.app_leftovers = found;
                    self.app_leftover_scanned = true;
                }
            }
        }
        while let Ok((key, icon)) = self.icon_rx.try_recv() {
            self.icon_pending.remove(&key);
            let handle = icon.map(|icon| {
                ctx.load_texture(
                    &key,
                    egui::ColorImage::from_rgba_unmultiplied([icon.width, icon.height], &icon.pixels),
                    egui::TextureOptions::LINEAR,
                )
            });
            self.icons.insert(key, handle);
            ctx.request_repaint();
        }
        {
            let mut locks = lock(&self.lock_scan);
            if locks.generation == self.lock_gen {
                if let Some(found) = locks.result.take() {
                    self.lock_truncated = locks.truncated;
                    match found {
                        Ok(holders) => {
                            self.lock_holders = holders;
                            self.lock_error = None;
                        }
                        Err(e) => {
                            self.lock_holders.clear();
                            self.lock_error = Some(e);
                        }
                    }
                }
            }
        }
        let running = lock(&self.job).running;
        if self.job_was_running && !running {
            self.drives = list_drives();
            self.history = history::load();
            *lock(&self.index) = IndexState::default();
            self.rows_for = None;
            self.items.clear();
            self.drives = list_drives();
            self.disk_health = self.drives.iter().map(|d| crate::smart::health(d.letter)).collect();
            self.start_scan();
            self.startup_loaded = false;
            self.interrupted = crate::repair::list();
            self.watch_loaded = false;
            self.privacy.clear();
            self.privacy_for = None;
            self.service_loaded = false;
            self.permission_loaded = false;
            self.telemetry_loaded = false;
            self.device_loaded = false;
            self.feature_loaded = false;
            self.reliability_loaded = false;
            self.power_plans.clear();
            self.lock_holders.clear();
            if let Some(app) = self.last_uninstalled.clone() {
                self.start_app_leftovers(app);
            }
        }
        if self.settings.tray_warn && self.last_space_check.elapsed() > Duration::from_secs(30) {
            self.last_space_check = std::time::Instant::now();
            self.drives = list_drives();
            if let Some(d) = self.drives.iter().find(|d| d.free < LOW_SPACE) {
                if !self.low_warned {
                    let text = format!("{}: has only {} free.", d.letter, human(d.free));
                    crate::tray::balloon(&text);
                    self.notice = Some(text);
                    self.low_warned = true;
                }
            } else {
                self.low_warned = false;
            }
        }
        self.job_was_running = running;
        let busy = running
            || lock(&self.scan).running
            || lock(&self.index).running
            || lock(&self.search_scan).running
            || lock(&self.apps).running
            || lock(&self.dupes).running
            || lock(&self.recover_scan).running
            || lock(&self.leftover_scan).running
            || lock(&self.startup_scan).running
            || lock(&self.privacy_scan).running
            || lock(&self.service_scan).running
            || lock(&self.permission_scan).running
            || lock(&self.telemetry_scan).running
            || lock(&self.device_scan).running
            || lock(&self.feature_scan).running
            || lock(&self.reliability_scan).running
            || lock(&self.lock_scan).running
            || lock(&self.app_leftover_scan).running
            || !self.icon_pending.is_empty();
        if busy {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
    }

    fn total(&self, f: impl Fn(&Suggestion) -> bool) -> u64 {
        self.items.iter().filter(|i| f(i)).map(|i| i.size).sum()
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
        self.sidebar(ctx);
        if matches!(
            self.page,
            Page::Clean | Page::Dupes | Page::Recover | Page::Apps | Page::PrivacyBrowser | Page::PrivacyTraces | Page::Power
        ) {
            self.selection_bar(ctx);
        }
        let bg = ctx.style().visuals.panel_fill;
        CentralPanel::default()
            .frame(Frame::new().fill(bg).inner_margin(Margin { left: 28, right: 28, top: 24, bottom: 12 }))
            .show(ctx, |ui| match self.page {
                Page::Overview => self.overview(ui),
                Page::Clean => self.clean(ui),
                Page::Dupes => self.dupes_page(ui),
                Page::Explore => self.explore(ui),
                Page::Apps => self.apps_page(ui),
                Page::Startup => self.startup_page(ui),
                Page::Recover => self.recover_page(ui),
                Page::Watch => self.watch_page(ui),
                Page::Locks => self.locks_page(ui),
                Page::PrivacyBrowser => self.privacy_page(ui, false),
                Page::PrivacyTraces => self.privacy_page(ui, true),
                Page::PrivacyPermissions => self.permissions_page(ui),
                Page::PrivacyTelemetry => self.telemetry_page(ui),
                Page::PrivacyDevices => self.devices_page(ui),
                Page::OptionalFeatures => self.features_page(ui),
                Page::Reliability => self.reliability_page(ui),
                Page::Services => self.services_page(ui),
                Page::Power => self.power_page(ui),
                Page::History => self.history_page(ui),
                Page::Settings => self.settings_page(ui),
            });
        self.confirm_dialog(ctx);
        self.uninstall_dialog(ctx);
        self.listing_dialog(ctx);
        self.undo_dialog(ctx);
        self.startup_dialog(ctx);
        self.service_dialog(ctx);
        self.permission_dialog(ctx);
        self.telemetry_dialog(ctx);
        self.device_dialog(ctx);
        self.feature_dialog(ctx);
        self.repair_dialog(ctx);
        self.lock_dialog(ctx);
        self.job_dialog(ctx);
        self.notice_dialog(ctx);
    }
}

// ---- Shell -------------------------------------------------------------------------------

impl App {
    fn sidebar(&mut self, ctx: &egui::Context) {
        SidePanel::left("nav")
            .exact_width(228.0)
            .resizable(false)
            .frame(Frame::new().fill(ctx.style().visuals.panel_fill).inner_margin(Margin::same(12)))
            .show(ctx, |ui| {
                let p = palette(ui);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    ui.add_space(8.0);
                    ui.label(strong(crate::brand::NAME, 18.0));
                });
                ui.add_space(12.0);
                ui.spacing_mut().item_spacing.y = 4.0;
                if self.nav_page != self.page {
                    self.nav_page = self.page;
                    self.nav_reveal = true;
                    if let Some(group) = self.page.group() {
                        if let Some(i) = NAV.iter().position(|g| g.label == group) {
                            self.nav_open[i] = true;
                        }
                    }
                }
                ScrollArea::vertical().auto_shrink([false, false]).max_height(ui.available_height() - 150.0).show(ui, |ui| {
                    for (gi, group) in NAV.iter().enumerate() {
                        if group.label.is_empty() {
                            for (page, label) in group.pages {
                                self.nav_item(ui, *page, label, false);
                            }
                            continue;
                        }
                        let open = self.nav_open[gi];
                        let size = egui::vec2(ui.available_width(), 30.0);
                        let (rect, r) = ui.allocate_exact_size(size, Sense::click());
                        if r.hovered() {
                            ui.painter().rect_filled(rect, CornerRadius::same(5), p.hover);
                        }
                        let (mark, text) = rect.split_left_right_at_x(rect.left() + 18.0);
                        theme::chevron(ui, mark, open, p.muted);
                        cell(ui, text.shrink2(egui::vec2(4.0, 0.0)), Layout::left_to_right(Align::Center), |ui| {
                            ui.label(RichText::new(group.label).small().color(p.muted));
                        });
                        if r.clicked() {
                            self.nav_open[gi] = !open;
                        }
                        if self.nav_open[gi] {
                            for (page, label) in group.pages {
                                self.nav_item(ui, *page, label, true);
                            }
                        }
                        ui.add_space(4.0);
                    }
                });
                self.nav_reveal = false;
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.add_space(4.0);
                    if self.admin {
                        ui.label(RichText::new("Running as administrator").small().color(p.muted));
                    } else if ui
                        .button("Restart as administrator")
                        .on_hover_text("Needed for Windows files and system-wide settings")
                        .clicked()
                    {
                        self.restart_as_admin(ctx);
                    }
                    ui.add_space(8.0);
                    ui.label(RichText::new("Drive").small().color(p.muted));
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        for d in self.drives.clone() {
                            let selected = d.letter == self.source;
                            let texture = self.texture(ui.ctx(), &format!("drive:{}", d.letter), || crate::icon::from_drive(d.letter));
                            let title = if d.letter == 'C' {
                                "Windows (C:)".to_string()
                            } else {
                                format!("Drive {}:", d.letter)
                            };
                            let (rect, r) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), Sense::click());
                            if selected || r.hovered() {
                                ui.painter().rect_filled(rect, CornerRadius::same(5), p.hover);
                            }
                            if selected {
                                ui.painter().rect_stroke(rect, CornerRadius::same(5), egui::Stroke::new(1.0_f32, p.accent), egui::StrokeKind::Inside);
                            }
                            let icon_rect = egui::Rect::from_center_size(rect.center(), egui::vec2(20.0, 20.0));
                            if let Some(texture) = texture {
                                ui.painter().image(
                                    texture.id(),
                                    icon_rect,
                                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                    egui::Color32::WHITE,
                                );
                            } else {
                                ui.put(icon_rect, Label::new(theme::icon('\u{EDA2}', 14.0)));
                            }
                            r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, &title));
                            if r.on_hover_text(format!("{title}\n{} free of {}", human(d.free), human(d.total))).clicked() {
                                self.select_drive(d.letter);
                            }
                        }
                    });
                    if let Some(c) = self.drives.iter().find(|d| d.letter == self.source) {
                        let low = c.free < LOW_SPACE;
                        let color = if low { p.danger } else { p.accent };
                        ui.label(RichText::new(format!("{} free on {}:", human(c.free), c.letter)).small().color(p.muted));
                        bar(ui, ui.available_width(), 6.0, c.used as f32 / c.total.max(1) as f32, color);
                    }
                });
            });
    }

    fn nav_item(&mut self, ui: &mut Ui, page: Page, label: &str, nested: bool) {
        let p = palette(ui);
        let selected = self.page == page;
        let size = egui::vec2(ui.available_width(), 34.0);
        let (rect, r) = ui.allocate_exact_size(size, Sense::click());
        if selected || r.hovered() {
            ui.painter().rect_filled(rect, CornerRadius::same(5), p.hover);
        }
        if selected {
            let mark = egui::Rect::from_center_size(
                rect.left_center() + egui::vec2(2.0, 0.0),
                egui::vec2(3.0, 16.0),
            );
            ui.painter().rect_filled(mark, CornerRadius::same(2), p.accent);
            if self.nav_reveal {
                ui.scroll_to_rect(rect, Some(Align::Center));
            }
        }
        let inset = if nested { 22.0 } else { 12.0 };
        cell(ui, rect.shrink2(egui::vec2(inset, 0.0)), Layout::left_to_right(Align::Center), |ui| {
            let color = if selected { p.text } else { p.muted };
            ui.label(theme::icon(page.icon(), 14.0).color(color));
            ui.add_space(8.0);
            ui.label(if selected { strong(label, 14.0) } else { RichText::new(label) });
        });
        r.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, true, selected, label));
        if r.clicked() {
            self.page = page;
        }
    }

    fn restart_as_admin(&mut self, ctx: &egui::Context) {
        if lock(&self.job).running {
            return;
        }
        let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
        if shell_open("runas", &exe, "").is_ok() {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    fn title(ui: &mut Ui, title: &str, subtitle: &str, right: impl FnOnce(&mut Ui)) {
        let p = palette(ui);
        ui.horizontal(|ui| {
            ui.heading(title);
            ui.with_layout(Layout::right_to_left(Align::Center), right);
        });
        ui.label(RichText::new(subtitle).color(p.muted));
        ui.add_space(10.0);
    }
}

// ---- Overview ----------------------------------------------------------------------------

impl App {
    fn overview(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.scan).running;
        let mut rescan = false;
        Self::title(
            ui,
            "Overview",
            &format!("See what is filling {}: and what you can do about it. Click a drive to switch.", self.source),
            |ui| {
                rescan = ui.add_enabled(!scanning, egui::Button::new("Scan again")).clicked();
            },
        );
        if rescan {
            self.disk_health = self.drives.iter().map(|d| crate::smart::health(d.letter)).collect();
            self.start_scan();
        }
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            let mut picked = None;
            for d in self.drives.clone() {
                let system = d.letter == 'C';
                let selected = d.letter == self.source;
                card(ui, |ui| {
                    let low = d.free < LOW_SPACE;
                    ui.horizontal(|ui| {
                        let title = if system { "Windows (C:)".into() } else { format!("Drive {}:", d.letter) };
                        let texture = self.texture(ui.ctx(), &format!("drive:{}", d.letter), || crate::icon::from_drive(d.letter));
                        Self::show_icon(ui, texture, '\u{EDA2}');
                        ui.label(strong(if selected { format!("{title}  · selected") } else { title }, 16.0));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let text = strong(format!("{} free", human(d.free)), 16.0);
                            ui.label(if low { text.color(p.danger) } else { text });
                        });
                    });
                    let color = if low { p.danger } else { p.accent };
                    bar(ui, ui.available_width(), if selected { 12.0 } else { 6.0 }, d.used as f32 / d.total.max(1) as f32, color);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("{} used of {}", human(d.used), human(d.total))).small().color(p.muted));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if !selected && ui.button("Manage this drive").clicked() {
                                picked = Some(d.letter);
                            }
                        });
                    });
                    if let Some(health) = self.disk_health.iter().find(|h| h.letter == d.letter) {
                        let color = if health.predict_failure == Some(true) { p.danger } else { p.muted };
                        ui.label(RichText::new(format!("{} · {}", health.name, health.detail)).small().color(color));
                    }
                });
            }
            if let Some(letter) = picked {
                self.select_drive(letter);
            }
            ui.add_space(8.0);
            self.scan_progress(ui);

            let caches = self.total(|i| i.section == Section::Cache);
            let folders = self.total(|i| i.section == Section::Folder && !i.options.is_empty());
            let files = self.total(|i| i.section == Section::File);
            let ready = !scanning;
            let rows = [
                (Page::Clean, "Caches and temporary files", "Safe to clear. Apps rebuild what they need.", ready.then_some(caches)),
                (Page::Clean, "Folders you can move or delete", "Developer tools, downloads and media.", ready.then_some(folders)),
                (Page::Clean, "Large personal files", "Files over 100 MB in your user folder.", ready.then_some(files)),
                (Page::Apps, "Installed apps", "Often the largest use of space. Sort by size and uninstall.", None),
                (Page::Explore, "Space explorer", "Open any folder on the selected drive to see what is inside.", None),
                (Page::Dupes, "Duplicate files", "Find extra copies in Downloads, Documents, Pictures, Videos, and Desktop.", None),
                (Page::Startup, "Startup items", "See what launches with Windows. Disable only what you do not need.", None),
            ];
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, (page, title, detail, size)) in rows.into_iter().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), Sense::click());
                    if r.hovered() {
                        ui.painter().rect_filled(rect.expand2(egui::vec2(8.0, 0.0)), CornerRadius::same(5), p.hover);
                    }
                    let (left, right) = rect.split_left_right_at_x(rect.right() - 130.0);
                    two_lines(ui, left, title, detail);
                    cell(ui, right, Layout::right_to_left(Align::Center), |ui| {
                        ui.label(theme::icon('\u{E76C}', 14.0).color(p.muted));
                        if let Some(size) = size {
                            ui.label(strong(human(size), 15.0));
                        }
                    });
                    if r.clicked() {
                        self.page = page;
                    }
                }
            });
        });
    }

    fn scan_progress(&self, ui: &mut Ui) {
        let p = palette(ui);
        let (running, stage, fraction) = {
            let s = lock(&self.scan);
            (s.running, s.stage.clone(), s.fraction)
        };
        if running {
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            bar(ui, ui.available_width(), 4.0, fraction, p.accent);
            ui.add_space(8.0);
        }
    }
}

fn capability_icon(capability: permissions::Capability) -> char {
    match capability {
        permissions::Capability::Camera => '\u{E722}',
        permissions::Capability::Microphone => '\u{E720}',
        permissions::Capability::Location => '\u{E707}',
        permissions::Capability::Notifications => '\u{EA8F}',
    }
}

fn permission_columns(ui: &Ui) -> (f32, f32) {
    let slot = 72.0;
    let name = (ui.available_width() - slot * 4.0).max(140.0);
    (name, slot)
}

fn permission_header(ui: &mut Ui) {
    let p = palette(ui);
    let (name, slot) = permission_columns(ui);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 40.0), Sense::hover());
    cell(ui, egui::Rect::from_min_size(rect.min, egui::vec2(name, 40.0)), Layout::left_to_right(Align::Center), |ui| {
        ui.label(RichText::new("App").small().color(p.muted));
    });
    for (i, capability) in permissions::CAPABILITIES.iter().enumerate() {
        let slot_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + name + slot * i as f32, rect.top()),
            egui::vec2(slot, 40.0),
        );
        cell(ui, slot_rect, Layout::top_down(Align::Center), |ui| {
            ui.label(theme::icon(capability_icon(*capability), 16.0).color(p.accent));
            ui.label(RichText::new(capability.label()).small().color(p.muted));
        });
    }
}

fn permission_choices(item: &permissions::PermissionItem, master: bool) -> &'static [permissions::Access] {
    if item.access == permissions::Access::Prompt {
        permissions::Access::choices(item.capability, false)
    } else {
        permissions::Access::choices(item.capability, master)
    }
}

fn permission_next(item: &permissions::PermissionItem, master: bool) -> permissions::Access {
    let choices = permission_choices(item, master);
    let index = choices.iter().position(|choice| *choice == item.access).unwrap_or(0);
    choices[(index + 1) % choices.len()]
}

fn permission_color(ui: &Ui, access: permissions::Access) -> egui::Color32 {
    let p = palette(ui);
    match access {
        permissions::Access::Allow => p.accent,
        permissions::Access::Prompt => p.warn,
        permissions::Access::Deny => p.muted,
    }
}

fn permission_slot(
    ui: &mut Ui,
    capability: permissions::Capability,
    item: Option<&permissions::PermissionItem>,
    master: bool,
    pending: &mut Option<(permissions::PermissionItem, permissions::Access)>,
) {
    let p = palette(ui);
    let id = item.map(|item| item.id.as_str()).unwrap_or(capability.label());
    ui.push_id(id, |ui| {
        ui.vertical_centered(|ui| {
            let sense = if item.is_some_and(|item| !item.locked) { Sense::click() } else { Sense::hover() };
            let (rect, response) = ui.allocate_exact_size(egui::vec2(36.0, 36.0), sense);
            let Some(item) = item else {
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    capability_icon(capability).to_string(),
                    egui::FontId::new(20.0, egui::FontFamily::Name("icons".into())),
                    p.muted.gamma_multiply(0.45),
                );
                response.on_hover_text(format!("{} is not listed for this app.", capability.label()));
                return;
            };
            let color = if item.locked {
                permission_color(ui, item.access).gamma_multiply(0.55)
            } else {
                permission_color(ui, item.access)
            };
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                capability_icon(capability).to_string(),
                egui::FontId::new(20.0, egui::FontFamily::Name("icons".into())),
                color,
            );
            if item.locked {
                ui.painter().text(
                    rect.right_bottom() + egui::vec2(-4.0, -4.0),
                    egui::Align2::RIGHT_BOTTOM,
                    '\u{E72E}'.to_string(),
                    egui::FontId::new(10.0, egui::FontFamily::Name("icons".into())),
                    p.muted,
                );
            }
            let hover = if item.locked {
                format!("{} · {}. {}", item.capability.label(), item.access.label(), item.lock_reason)
            } else {
                format!("{} · {}", item.capability.label(), item.access.label())
            };
            let response = response.on_hover_text(hover);
            if !item.locked {
                if response.hovered() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                if response.clicked() {
                    *pending = Some((item.clone(), permission_next(item, master)));
                }
            }
        });
    });
}

fn permission_board_row(
    ui: &mut Ui,
    row: &permissions::PermissionRow,
    master: bool,
    pending: &mut Option<(permissions::PermissionItem, permissions::Access)>,
) {
    let (name_w, slot) = permission_columns(ui);
    let row_h = 56.0;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), row_h), Sense::hover());
    two_lines(
        ui,
        egui::Rect::from_min_size(rect.min, egui::vec2(name_w - 8.0, row_h)),
        &row.name,
        &row.detail,
    );
    for (i, capability) in permissions::CAPABILITIES.iter().enumerate() {
        let slot_rect = egui::Rect::from_min_size(
            egui::pos2(rect.left() + name_w + slot * i as f32, rect.top()),
            egui::vec2(slot, row_h),
        );
        cell(ui, slot_rect, Layout::top_down(Align::Center), |ui| {
            ui.add_space(10.0);
            permission_slot(ui, *capability, row.slots[capability.index()].as_ref(), master, pending);
        });
    }
}

fn two_lines(ui: &mut Ui, rect: egui::Rect, title: &str, detail: &str) {
    let p = palette(ui);
    let inner = egui::Rect::from_center_size(rect.center(), egui::vec2(rect.width(), 40.0));
    cell(ui, inner, Layout::top_down(Align::Min), |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.add(Label::new(strong(title, 14.0)).truncate());
        ui.add(Label::new(RichText::new(detail).small().color(p.muted)).truncate());
    });
}

// ---- Clean up ----------------------------------------------------------------------------

impl App {
    fn clean(&mut self, ui: &mut Ui) {
        let scanning = lock(&self.scan).running;
        let mut rescan = false;
        Self::title(ui, "Clean up", "Choose what to do with each item. Nothing changes until you confirm.", |ui| {
            rescan = ui.add_enabled(!scanning, egui::Button::new("Scan again")).clicked();
        });
        if rescan {
            self.start_scan();
        }
        self.scan_progress(ui);
        let can_move = self.drives.iter().any(|d| d.letter != self.source);
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (section, name) in [
                (Section::Cache, "Caches and temporary files"),
                (Section::Browser, "Browser leftovers"),
                (Section::Folder, "Folders"),
                (Section::File, "Large files"),
                (Section::Windows, "Windows"),
            ] {
                let mut group: Vec<&mut Suggestion> = self
                    .items
                    .iter_mut()
                    .filter(|i| i.section == section && !(section == Section::Browser && browser::is_privacy_id(&i.id)))
                    .collect();
                if group.is_empty() {
                    continue;
                }
                group.sort_by_key(|i| std::cmp::Reverse(i.size));
                section_header(ui, name, &mut group);
                card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    for (i, item) in group.into_iter().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        item_row(ui, item, can_move);
                    }
                });
                ui.add_space(14.0);
            }
        });
    }

    fn selection_bar(&mut self, ctx: &egui::Context) {
        let chosen: Vec<Suggestion> = if self.page == Page::Dupes {
            dupes::extras(&self.dupe_groups)
        } else if self.page == Page::Recover {
            self.recover.iter().filter(|i| i.selected).cloned().collect()
        } else if self.page == Page::Apps {
            let mut chosen: Vec<_> = self.app_leftovers.iter().filter(|i| i.selected).cloned().collect();
            if self.app_orphans {
                chosen.extend(self.watch_leftovers.iter().filter(|i| i.selected).cloned());
            }
            chosen
        } else if matches!(self.page, Page::PrivacyBrowser | Page::PrivacyTraces | Page::Power) {
            self.privacy.iter().filter(|i| i.selected).cloned().collect()
        } else {
            self.items.iter().filter(|i| i.selected).cloned().collect()
        };
        if chosen.is_empty() {
            return;
        }
        let fill = ctx.style().visuals.window_fill;
        TopBottomPanel::bottom("selection")
            .frame(Frame::new().fill(fill).inner_margin(Margin::symmetric(28, 12)))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let size: u64 = chosen.iter().map(|i| i.size).sum();
                    ui.label(strong(format!("{} selected, {}", chosen.len(), human(size)), 15.0));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let idle = !lock(&self.job).running;
                        if theme::primary(ui, idle, "Review").clicked() {
                            self.review(chosen);
                        }
                        if ui.button("Clear selection").clicked() {
                            self.items.iter_mut().for_each(|i| i.selected = false);
                            self.recover.iter_mut().for_each(|i| i.selected = false);
                            self.privacy.iter_mut().for_each(|i| i.selected = false);
                            self.app_leftovers.iter_mut().for_each(|i| i.selected = false);
                            self.watch_leftovers.iter_mut().for_each(|i| i.selected = false);
                            for group in &mut self.dupe_groups {
                                for file in &mut group.files {
                                    file.selected = false;
                                }
                            }
                        }
                    });
                });
            });
    }
}

fn section_header(ui: &mut Ui, name: &str, group: &mut [&mut Suggestion]) {
    let p = palette(ui);
    ui.horizontal(|ui| {
        ui.label(strong(name, 15.0));
        ui.label(RichText::new(human(group.iter().map(|i| i.size).sum())).color(p.muted));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if name.starts_with("Caches") || name.starts_with("Browser") {
                let all = group.iter().all(|i| i.selected);
                if ui.button(if all { "Select none" } else { "Select all" }).clicked() {
                    group.iter_mut().for_each(|i| i.selected = !all);
                }
            }
        });
    });
}

fn item_row(ui: &mut Ui, item: &mut Suggestion, can_move: bool) {
    let p = palette(ui);
    let (rect, row) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 54.0), Sense::click());
    let usable = !item.options.is_empty();
    if row.hovered() && usable {
        ui.painter().rect_filled(rect.expand2(egui::vec2(8.0, 0.0)), CornerRadius::same(5), p.hover);
    }
    let (rest, size) = rect.split_left_right_at_x(rect.right() - 80.0);
    let (rest, action) = rest.split_left_right_at_x(rest.right() - 176.0);
    let (rest, risk) = rest.split_left_right_at_x(rest.right() - 84.0);
    let (check, text) = rest.split_left_right_at_x(rest.left() + 32.0);

    cell(ui, check, Layout::left_to_right(Align::Center), |ui| {
        ui.add_enabled(usable, egui::Checkbox::without_text(&mut item.selected));
    });
    two_lines(ui, text, &item.title, &item.detail);
    cell(ui, risk, Layout::left_to_right(Align::Center), |ui| {
        let color = match item.risk {
            Risk::Low => p.muted,
            Risk::Medium => p.warn,
            Risk::High => p.danger,
        };
        if usable {
            ui.label(RichText::new(item.risk.label()).small().color(color))
                .on_hover_text(format!("{}\n\n{}", item.risk.advice(), item.detail));
        }
    });
    cell(ui, action, Layout::left_to_right(Align::Center), |ui| {
        if !usable {
            ui.label(RichText::new("Use its own settings").small().color(p.muted));
        } else if item.options.len() == 1 {
            ui.label(item.action.label()).on_hover_text(item.risk.advice());
        } else {
            if !can_move && item.action == Action::Move {
                item.action = Action::Recycle;
            }
            ComboBox::from_id_salt(&item.id).width(150.0).selected_text(item.action.label()).show_ui(ui, |ui| {
                for &a in item.options.iter().filter(|&&a| can_move || a != Action::Move) {
                    if ui.selectable_value(&mut item.action, a, a.label()).clicked() {
                        item.selected = true;
                    }
                }
            });
        }
    });
    cell(ui, size, Layout::right_to_left(Align::Center), |ui| {
        ui.label(strong(human(item.size), 14.0));
    });
    let row = row.on_hover_text(item.path.display().to_string());
    if row.clicked() && usable {
        item.selected = !item.selected;
    }
}

// ---- Space explorer ----------------------------------------------------------------------

impl App {
    fn explore(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let (running, bytes, unreadable, sizes, fast) = {
            let s = lock(&self.index);
            (s.running, s.bytes, s.unreadable, s.sizes.clone(), s.fast)
        };
        let mut refresh = false;
        Self::title(ui, "Space explorer", &format!("Folders on {}:, largest first. The map shows what fills this folder.", self.source), |ui| {
            refresh = ui.add_enabled(!running, egui::Button::new("Refresh")).clicked();
        });
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.search_text).hint_text("Search files and folders").desired_width(280.0).margin(Margin::symmetric(8, 6)));
            if lock(&self.search_scan).running {
                ui.spinner();
                let stage = lock(&self.search_scan).stage.clone();
                ui.label(RichText::new(stage).color(p.muted));
            } else if !self.search_hits.is_empty() {
                ui.label(RichText::new(format!("{} items indexed", self.search_hits.len())).small().color(p.muted));
            }
        });
        if refresh || (!running && sizes.is_none()) {
            self.start_index();
        } else if !lock(&self.search_scan).running && self.search_hits.is_empty() {
            self.start_search_index();
        }
        if self.search_text.trim().len() >= 2 {
            let mut found = crate::search::query(&self.search_hits, &self.search_text);
            if let Some(sizes) = sizes.as_ref() {
                crate::search::apply_folder_sizes(&mut found, sizes);
            }
            ui.label(RichText::new(format!("{} matches", found.len())).color(p.muted));
            ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                for hit in found {
                    ui.horizontal(|ui| {
                        if ui.link(&hit.name).clicked() {
                            if hit.is_dir {
                                self.dir = hit.path.clone();
                                self.search_text.clear();
                            } else {
                                let _ = shell_open("open", "explorer.exe", &format!("/select,\"{}\"", hit.path.display()));
                            }
                        }
                        ui.label(RichText::new(human(hit.size)).color(p.muted));
                        ui.label(RichText::new(hit.path.display().to_string()).small().color(p.muted));
                    });
                }
            });
            return;
        }
        let Some(sizes) = sizes else {
            let used = self.drives.iter().find(|d| d.letter == self.source).map_or(1, |d| d.used.max(1));
            ui.label(RichText::new(format!("Measuring {}:… {} so far", self.source, human(bytes))).color(p.muted));
            bar(ui, ui.available_width(), 4.0, bytes as f32 / used as f32, p.accent);
            return;
        };
        while !self.dir.is_dir() && self.dir.pop() {}
        if self.rows_for.as_ref() != Some(&self.dir) {
            self.rows = explorer::list(&self.dir, &sizes);
            self.rows_for = Some(self.dir.clone());
        }

        let mut go: Option<PathBuf> = None;
        ui.horizontal_wrapped(|ui| {
            let mut crumbs: Vec<&Path> = self.dir.ancestors().collect();
            crumbs.reverse();
            for (i, c) in crumbs.iter().enumerate() {
                if i > 0 {
                    ui.label(theme::icon('\u{E76C}', 14.0).color(p.muted));
                }
                let name = c.file_name().map_or(format!("{}:", self.source).into(), |n| n.to_string_lossy());
                if i + 1 == crumbs.len() {
                    ui.label(strong(name, 14.0));
                } else if ui.link(name).clicked() {
                    go = Some(c.to_path_buf());
                }
            }
        });
        let total = sizes.get(&self.dir).copied().unwrap_or(0);
        let mut note = format!("{} in this folder", human(total));
        if fast {
            note += ". Read from the NTFS file table";
        } else if !self.admin {
            note += ". Restart as administrator for the fast NTFS scan";
        }
        if unreadable > 0 && !self.admin {
            note += &format!(". {unreadable} folders on {}: could not be read without administrator rights", self.source);
        }
        ui.label(RichText::new(note).small().color(p.muted));
        ui.add_space(4.0);
        if let Some(picked) = treemap(ui, &self.rows, total) {
            go = Some(picked);
        }
        ui.add_space(8.0);

        let mut act: Option<(explorer::Row, Action)> = None;
        let mut lock_pick: Option<PathBuf> = None;
        let can_move = self.drives.iter().any(|d| d.letter != self.source);
        ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, 48.0, self.rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &self.rows[range] {
                let width = ui.available_width() - 12.0;
                let (rect, r) = ui.allocate_exact_size(egui::vec2(width, 48.0 - 8.0 + 8.0), Sense::click());
                if r.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(5), p.hover);
                }
                let inner = rect.shrink2(egui::vec2(10.0, 0.0));
                let (rest, menu) = inner.split_left_right_at_x(inner.right() - 90.0);
                let (rest, size) = rest.split_left_right_at_x(rest.right() - 90.0);
                let (name, share) = rest.split_left_right_at_x(rest.right() - 190.0);
                cell(ui, name, Layout::left_to_right(Align::Center), |ui| {
                    let text = if row.is_dir { strong(&row.name, 14.0) } else { RichText::new(&row.name) };
                    ui.add(Label::new(text).truncate());
                });
                cell(ui, share, Layout::left_to_right(Align::Center), |ui| {
                    bar(ui, 170.0, 6.0, row.size as f32 / total.max(1) as f32, p.accent);
                });
                cell(ui, size, Layout::right_to_left(Align::Center), |ui| {
                    ui.label(human(row.size));
                });
                cell(ui, menu, Layout::right_to_left(Align::Center), |ui| {
                    ui.menu_button("Actions", |ui| {
                        if ui.button("Show in File Explorer").clicked() {
                            let _ = shell_open("open", "explorer.exe", &format!("/select,\"{}\"", row.path.display()));
                            ui.close_menu();
                        }
                        if ui.button("Who is using this?").clicked() {
                            lock_pick = Some(row.path.clone());
                            ui.close_menu();
                        }
                        if can_modify(&row.path) {
                            for a in [Action::Move, Action::Recycle, Action::Delete] {
                                if a == Action::Move && !can_move {
                                    continue;
                                }
                                if ui.button(format!("{}…", a.label())).clicked() {
                                    act = Some((row.clone(), a));
                                    ui.close_menu();
                                }
                            }
                        } else {
                            ui.label(RichText::new("Protected from changes here").small().color(p.muted));
                        }
                    });
                });
                if r.clicked() && row.is_dir {
                    go = Some(row.path.clone());
                }
            }
        });
        if let Some((row, action)) = act {
            let item = if row.is_dir { folder_item(&row.path, row.size) } else { file_item(&row.path, row.size) };
            self.review(vec![Suggestion { action, ..item }]);
        }
        if let Some(dir) = go {
            self.dir = dir;
        }
        if let Some(path) = lock_pick {
            self.open_locks(path);
        }
    }
}

fn treemap(ui: &mut Ui, rows: &[explorer::Row], total: u64) -> Option<PathBuf> {
    let items: Vec<&explorer::Row> = rows.iter().filter(|r| r.size > 0).take(36).collect();
    if items.is_empty() || total == 0 {
        return None;
    }
    let p = palette(ui);
    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 168.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(6), p.card);
    let mut tiles = Vec::new();
    split_treemap(&items, rect.shrink(2.0), &mut tiles);
    let mut picked = None;
    for (i, (row, tile)) in tiles.into_iter().enumerate() {
        let shade = 30 + ((i * 19) % 90) as u8;
        let fill = egui::Color32::from_rgb(
            p.accent.r().saturating_sub(shade / 4),
            p.accent.g().saturating_add(shade / 5),
            p.accent.b(),
        );
        ui.painter().rect_filled(tile.shrink(1.0), CornerRadius::same(3), fill);
        if tile.width() > 48.0 && tile.height() > 18.0 {
            ui.painter().text(
                tile.left_top() + egui::vec2(6.0, 4.0),
                egui::Align2::LEFT_TOP,
                &row.name,
                egui::FontId::proportional(12.0),
                p.on_accent,
            );
        }
        let response = ui.interact(tile, Id::new(("treemap", &row.path)), Sense::click());
        let response = response.on_hover_text(format!("{}  {}", row.name, human(row.size)));
        if response.clicked() && row.is_dir {
            picked = Some(row.path.clone());
        }
    }
    picked
}

fn split_treemap<'a>(items: &[&'a explorer::Row], rect: egui::Rect, out: &mut Vec<(&'a explorer::Row, egui::Rect)>) {
    if items.is_empty() || rect.width() < 2.0 || rect.height() < 2.0 {
        return;
    }
    if items.len() == 1 {
        out.push((items[0], rect));
        return;
    }
    let total: u64 = items.iter().map(|r| r.size).sum::<u64>().max(1);
    let mut acc = 0u64;
    let mut cut = 1;
    for (i, row) in items.iter().enumerate() {
        acc += row.size;
        cut = i + 1;
        if acc * 2 >= total {
            break;
        }
    }
    cut = cut.clamp(1, items.len() - 1);
    let left_size: u64 = items[..cut].iter().map(|r| r.size).sum();
    let share = left_size as f32 / total as f32;
    if rect.width() >= rect.height() {
        let w = (rect.width() * share).clamp(1.0, rect.width() - 1.0);
        let left = egui::Rect::from_min_size(rect.min, egui::vec2(w, rect.height()));
        let right = egui::Rect::from_min_max(egui::pos2(rect.left() + w, rect.top()), rect.max);
        split_treemap(&items[..cut], left, out);
        split_treemap(&items[cut..], right, out);
    } else {
        let h = (rect.height() * share).clamp(1.0, rect.height() - 1.0);
        let top = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), h));
        let bottom = egui::Rect::from_min_max(egui::pos2(rect.left(), rect.top() + h), rect.max);
        split_treemap(&items[..cut], top, out);
        split_treemap(&items[cut..], bottom, out);
    }
}

// ---- Installed apps ----------------------------------------------------------------------

impl App {
    fn apps_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let (running, loaded, generation) = {
            let s = lock(&self.apps);
            (s.running, s.loaded, s.generation)
        };
        if !running && !loaded {
            self.start_apps();
        }
        let mut refresh = false;
        Self::title(ui, "Installed apps", "Uninstalling opens the app's own uninstaller. Leftover folders are listed for review afterward.", |ui| {
            refresh = ui.add_enabled(!running, egui::Button::new("Refresh")).clicked();
            if let Some(app) = self.last_uninstalled.clone() {
                let scanning = lock(&self.app_leftover_scan).running;
                if ui.add_enabled(!scanning, egui::Button::new("Scan leftovers")).clicked() {
                    self.start_app_leftovers(app);
                }
            }
            if ui.button("Store apps").on_hover_text("Open Windows Settings, where Store apps can be moved or removed").clicked() {
                let _ = shell_open("open", "ms-settings:appsfeatures", "");
            }
            if ui.button("Find orphaned folders").clicked() {
                self.app_orphans = true;
                if !lock(&self.leftover_scan).running {
                    self.start_leftovers();
                }
            }
        });
        if refresh {
            self.icons.retain(|k, _| !k.starts_with("app:"));
            self.icon_pending.retain(|k| !k.starts_with("app:"));
            self.apps_view_key = None;
            self.start_apps();
        }
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.app_search).hint_text("Search apps").desired_width(260.0).margin(Margin::symmetric(8, 6)));
            ui.label(RichText::new("Sort by").color(p.muted));
            for (sort, name) in [(AppSort::Size, "Size"), (AppSort::Name, "Name"), (AppSort::Date, "Newest")] {
                ui.selectable_value(&mut self.app_sort, sort, name);
            }
            ui.selectable_value(&mut self.app_broken_only, false, "All");
            ui.selectable_value(&mut self.app_broken_only, true, "Broken");
            if running {
                ui.spinner();
                ui.label(RichText::new("Measuring").color(p.muted));
            }
        });
        ui.add_space(4.0);

        let leftover_running = lock(&self.app_leftover_scan).running;
        if leftover_running {
            ui.horizontal(|ui| {
                ui.spinner();
                let name = lock(&self.app_leftover_scan).app_name.clone();
                ui.label(RichText::new(format!("Looking for leftover folders from {name}…")).color(p.muted));
            });
        } else if let Some(app) = &self.last_uninstalled {
            if !self.app_leftover_scanned {
                ui.label(RichText::new(format!("When {} finishes uninstalling, click Scan leftovers.", app.name)).color(p.muted));
            } else {
                let n = self.app_leftovers.len();
                let text = if n == 0 {
                    format!("No leftover folders stood out for {}.", app.name)
                } else if n == 1 {
                    format!("Found 1 leftover folder for {}. Review before recycling.", app.name)
                } else {
                    format!("Found {n} leftover folders for {}. Review before recycling.", app.name)
                };
                ui.label(RichText::new(text).color(p.muted));
                if n > 0 {
                    let can_move = false;
                    card(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, item) in self.app_leftovers.iter_mut().enumerate() {
                            if i > 0 {
                                ui.separator();
                            }
                            item_row(ui, item, can_move);
                        }
                    });
                }
            }
            ui.add_space(8.0);
        }

        if self.app_orphans {
            let scanning = lock(&self.leftover_scan).running;
            if scanning {
                ui.horizontal(|ui| {
                    ui.spinner();
                    let stage = lock(&self.leftover_scan).stage.clone();
                    ui.label(RichText::new(format!("{stage}…")).color(p.muted));
                });
            } else if self.watch_loaded {
                let n = self.watch_leftovers.len();
                let text = if n == 0 {
                    "No orphaned install folders stood out.".into()
                } else if n == 1 {
                    "Found 1 orphaned folder. Review before recycling.".into()
                } else {
                    format!("Found {n} orphaned folders. Review before recycling.")
                };
                ui.label(RichText::new(text).color(p.muted));
                if n > 0 {
                    let can_move = false;
                    card(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (i, item) in self.watch_leftovers.iter_mut().enumerate() {
                            if i > 0 {
                                ui.separator();
                            }
                            item_row(ui, item, can_move);
                        }
                    });
                }
            }
            ui.add_space(8.0);
        }

        let needle = self.app_search.trim().to_lowercase();
        let view_key = (generation, needle.clone(), self.app_sort, self.app_broken_only, self.source);
        if self.apps_view_key.as_ref() != Some(&view_key) {
            let mut list = lock(&self.apps).apps.clone();
            list.retain(|a| {
                let text = needle.is_empty()
                    || a.name.to_lowercase().contains(&needle)
                    || a.publisher.to_lowercase().contains(&needle);
                text && app_on_drive(a, self.source) && (!self.app_broken_only || a.broken.is_some())
            });
            match self.app_sort {
                AppSort::Size => list.sort_by_key(|a| std::cmp::Reverse(a.size)),
                AppSort::Name => list.sort_by_key(|a| a.name.to_lowercase()),
                AppSort::Date => list.sort_by(|a, b| b.installed.cmp(&a.installed)),
            }
            self.apps_view = list;
            self.apps_view_key = Some(view_key);
        }
        let list = self.apps_view.clone();
        ScrollArea::vertical().id_salt("apps-list").auto_shrink([false, false]).show_rows(ui, 56.0, list.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for app in &list[range] {
                let (rect, r) = ui.allocate_exact_size(egui::vec2(ui.available_width() - 12.0, 56.0), Sense::hover());
                if r.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(5), p.hover);
                }
                let inner = rect.shrink2(egui::vec2(10.0, 0.0));
                let (rest, button) = inner.split_left_right_at_x(inner.right() - 128.0);
                let (rest, size) = rest.split_left_right_at_x(rest.right() - 90.0);
                let (name, date) = rest.split_left_right_at_x(rest.right() - 100.0);
                let (icon_rect, name) = name.split_left_right_at_x(name.left() + 28.0);
                let texture = self.app_icon(ui.ctx(), app);
                cell(ui, icon_rect, Layout::left_to_right(Align::Center), |ui| {
                    Self::show_icon(ui, texture, '\u{E71D}');
                });
                let subtitle = app.broken.clone().unwrap_or_else(|| app.publisher.clone());
                two_lines(ui, name, &app.name, &subtitle);
                cell(ui, date, Layout::left_to_right(Align::Center), |ui| {
                    ui.label(RichText::new(&app.installed).small().color(p.muted));
                });
                cell(ui, size, Layout::right_to_left(Align::Center), |ui| {
                    if app.size == 0 {
                        ui.label(RichText::new("Unknown").color(p.muted));
                    } else if app.measured {
                        ui.label(strong(human(app.size), 14.0));
                    } else {
                        ui.label(RichText::new(format!("~{}", human(app.size))).color(p.muted))
                            .on_hover_text("Reported by the installer, not measured");
                    }
                });
                cell(ui, button, Layout::right_to_left(Align::Center), |ui| {
                    if app.broken.is_some() {
                        if ui.button("Remove listing").clicked() {
                            self.listing_pending = Some(app.clone());
                        }
                    } else if ui.button("Uninstall").clicked() {
                        self.removing = Some(app.clone());
                    }
                });
            }
        });
    }
}

// ---- History -----------------------------------------------------------------------------

impl App {
    fn history_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        Self::title(ui, "History", "Moves, redirected caches, startup, services, permissions, and privacy switches can be undone here. Recycled items can be restored from the Recycle Bin.", |_| {});
        let entries = match &self.history {
            Ok(e) if e.is_empty() => {
                ui.label(RichText::new("Nothing yet.").color(p.muted));
                return;
            }
            Ok(e) => e.clone(),
            Err(e) => {
                ui.label(RichText::new(e).color(p.danger));
                return;
            }
        };
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, e) in entries.iter().rev().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), Sense::hover());
                    let (rest, button) = rect.split_left_right_at_x(rect.right() - 90.0);
                    let (text, size) = rest.split_left_right_at_x(rest.right() - 90.0);
                    let what = match e.action {
                        Action::Clean => "Cleaned",
                        Action::Move => "Moved",
                        Action::Recycle => "Recycled",
                        Action::Delete => "Deleted",
                        Action::EmptyBin => "Emptied",
                        Action::HibernateOff => "Turned off",
                        Action::StartupOff => "Disabled",
                        Action::StartupOn => "Enabled",
                        Action::DismCleanup => "Cleaned WinSxS",
                        Action::Compact => "Compacted",
                        Action::ClearClipboard => "Cleared",
                        Action::SetPowerPlan => "Changed power plan",
                        Action::SetVisualFx => "Changed appearance",
                        Action::ServiceOff => "Disabled",
                        Action::ServiceOn => "Enabled",
                        Action::RemoveListing => "Removed listing",
                        Action::PermissionAllow => "Enabled",
                        Action::PermissionDeny => "Disabled",
                        Action::PermissionAsk => "Ask first",
                        Action::PrivacyOn => "Turned on",
                        Action::PrivacyOff => "Turned off",
                        Action::DeviceForget => "Forgot",
                        Action::DeviceRemove => "Removed",
                        Action::FeatureOn => "Turned on",
                        Action::FeatureOff => "Turned off",
                    };
                    let detail = match (&e.status, &e.to) {
                        (Status::InProgress, _) => format!(
                            "{}  Interrupted. The original is at {} or beside it, ending in .diskwise-old",
                            e.when, e.from.display()
                        ),
                        (_, Some(to)) => format!("{}  {} → {}", e.when, e.from.display(), to.display()),
                        _ => format!("{}  {}", e.when, e.from.display()),
                    };
                    two_lines(ui, text, &format!("{what}: {}", e.title), &detail);
                    cell(ui, size, Layout::right_to_left(Align::Center), |ui| {
                        ui.label(human(e.size));
                    });
                    cell(ui, button, Layout::right_to_left(Align::Center), |ui| {
                        if e.can_undo() {
                            if ui.button("Undo").clicked() {
                                self.undoing = Some(e.clone());
                            }
                        } else if e.status == Status::Undone {
                            ui.label(RichText::new("Undone").small().color(p.muted));
                        }
                    });
                }
            });
        });
    }
}

// ---- Duplicates --------------------------------------------------------------------------

impl App {
    fn dupes_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let running = lock(&self.dupes).running;
        let mut scan = false;
        Self::title(ui, "Duplicates", "Find extra copies of the same file. Nothing is removed until you confirm.", |ui| {
            scan = ui.add_enabled(!running, egui::Button::new("Scan")).clicked();
        });
        ui.horizontal(|ui| {
            ui.label("Also scan");
            ui.add(TextEdit::singleline(&mut self.dupe_extra).hint_text(r"Optional folder, for example D:\Photos").desired_width(360.0));
        });
        ui.add_space(8.0);
        if scan {
            self.start_dupes();
        }
        if running {
            ui.label(RichText::new("Looking for duplicate files…").color(p.muted));
            ui.spinner();
            return;
        }
        if self.dupe_groups.is_empty() {
            ui.label(RichText::new("No duplicate groups yet. Scan to look in your personal folders.").color(p.muted));
            return;
        }
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for (gi, group) in self.dupe_groups.iter_mut().enumerate() {
                card(ui, |ui| {
                    ui.label(strong(format!("{} each, {} copies", human(group.size), group.files.len()), 14.0));
                    let mut keep_pick = None;
                    for fi in 0..group.files.len() {
                        let keep = group.files[fi].keep;
                        let path = group.files[fi].path.display().to_string();
                        ui.horizontal(|ui| {
                            if ui.radio(keep, "Keep").clicked() {
                                keep_pick = Some(fi);
                            }
                            ui.add_enabled(!keep, egui::Checkbox::new(&mut group.files[fi].selected, "Recycle"));
                            ui.add(Label::new(path.clone()).truncate()).on_hover_text(path);
                        });
                    }
                    if let Some(fi) = keep_pick {
                        for (i, file) in group.files.iter_mut().enumerate() {
                            file.keep = i == fi;
                            if file.keep {
                                file.selected = false;
                            }
                        }
                    }
                    let _ = gi;
                });
                ui.add_space(8.0);
            }
        });
    }
}

// ---- Startup -----------------------------------------------------------------------------

impl App {
    fn startup_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.startup_scan).running;
        let mut refresh = false;
        Self::title(ui, "Startup", "Logon items, scheduled tasks, and Explorer add-ons. Windows and Microsoft entries are marked high risk.", |ui| {
            refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
        });
        if !scanning && (refresh || !self.startup_loaded) {
            self.start_startup();
        }
        ui.horizontal(|ui| {
            for filter in [
                startup::StartupGroupFilter::All,
                startup::StartupGroupFilter::Logon,
                startup::StartupGroupFilter::Task,
                startup::StartupGroupFilter::Explorer,
            ] {
                if ui.selectable_label(self.startup_filter == filter, filter.label()).clicked() {
                    self.startup_filter = filter;
                }
            }
        });
        let scanning = scanning || lock(&self.startup_scan).running;
        let shown: Vec<_> = self.startup.iter().filter(|item| self.startup_filter.keeps(item.group)).cloned().collect();
        if scanning {
            let stage = lock(&self.startup_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if shown.is_empty() {
                return;
            }
        } else if self.startup_loaded {
            let n = shown.len();
            let text = if n == 0 {
                "No startup items found.".into()
            } else if n == 1 {
                "Found 1 startup item.".into()
            } else {
                format!("Found {n} startup items.")
            };
            ui.label(RichText::new(text).color(p.muted));
            if n == 0 {
                return;
            }
        } else if shown.is_empty() {
            return;
        }
        let mut pending = None;
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, item) in shown.iter().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), Sense::hover());
                    let (rest, button) = rect.split_left_right_at_x(rect.right() - 100.0);
                    let (text, risk) = rest.split_left_right_at_x(rest.right() - 90.0);
                    let missing = if item.exists { "" } else { "  · target missing" };
                    let detail = format!("{}  {}{missing}", item.location, item.command);
                    two_lines(ui, text, &item.name, &detail);
                    cell(ui, risk, Layout::left_to_right(Align::Center), |ui| {
                        let color = match item.risk {
                            Risk::Low => p.muted,
                            Risk::Medium => p.warn,
                            Risk::High => p.danger,
                        };
                        ui.label(RichText::new(item.risk.label()).small().color(color))
                            .on_hover_text(item.risk.advice());
                    });
                    cell(ui, button, Layout::right_to_left(Align::Center), |ui| {
                        if item.locked {
                            ui.label(RichText::new("Locked").small().color(p.muted));
                        } else if item.enabled {
                            if ui.button("Disable").clicked() {
                                pending = Some((item.clone(), true));
                            }
                        } else if ui.button("Enable").clicked() {
                            pending = Some((item.clone(), false));
                        }
                    });
                }
            });
        });
        if let Some(choice) = pending {
            self.startup_pending = Some(choice);
        }
    }
}

// ---- Privacy and performance -------------------------------------------------------------

impl App {
    fn privacy_page(&mut self, ui: &mut Ui, traces: bool) {
        let p = palette(ui);
        let scanning = lock(&self.privacy_scan).running;
        let mut refresh = false;
        let (title, detail) = if traces {
            ("Traces", "Recent files, jump lists, clipboard, and activity history. Passwords and bookmarks are never touched.")
        } else {
            ("Browser privacy", "Cookies, history, and sessions. Close the browser first. Passwords and bookmarks stay.")
        };
        Self::title(ui, title, detail, |ui| {
            refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
        });
        let page = if traces { Page::PrivacyTraces } else { Page::PrivacyBrowser };
        if !scanning && (refresh || self.privacy_for != Some(page)) {
            self.privacy.clear();
            self.privacy_for = Some(page);
            self.start_privacy(traces);
        }
        let scanning = scanning || lock(&self.privacy_scan).running;
        if scanning {
            let stage = lock(&self.privacy_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.privacy.is_empty() {
                return;
            }
        } else if self.privacy.is_empty() {
            ui.label(RichText::new("Nothing stood out.").color(p.muted));
            return;
        } else {
            ui.label(RichText::new(format!("Found {} items.", self.privacy.len())).color(p.muted));
        }
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, item) in self.privacy.iter_mut().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    item_row(ui, item, false);
                }
            });
        });
    }

    fn permissions_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.permission_scan).running;
        let mut refresh = false;
        Self::title(
            ui,
            "Permissions",
            "Click an icon to cycle Enable, Ask, or Disable. Blue is on, yellow asks first, grey is off. Nothing changes until you confirm.",
            |ui| {
                refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
            },
        );
        if !scanning && (refresh || !self.permission_loaded) {
            self.start_permissions();
        }
        ui.horizontal(|ui| {
            ui.add(TextEdit::singleline(&mut self.permission_search).hint_text("Search apps").desired_width(260.0).margin(Margin::symmetric(8, 6)));
            if ui.button("Windows Settings").clicked() {
                let _ = shell_open("open", "ms-settings:privacy", "");
            }
        });
        ui.add_space(8.0);
        let scanning = scanning || lock(&self.permission_scan).running;
        if scanning {
            let stage = lock(&self.permission_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.permissions.is_empty() {
                return;
            }
        }
        let needle = self.permission_search.trim().to_lowercase();
        let board = permissions::board(&self.permissions);
        if self.permissions.iter().any(|item| item.capability == permissions::Capability::Location && item.locked) {
            ui.label(RichText::new("Windows has turned location off for this PC. Restart as administrator to change it.").small().color(p.warn));
            ui.add_space(6.0);
        }
        Frame::new().inner_margin(Margin::symmetric(16, 0)).show(ui, |ui| {
            permission_header(ui);
        });
        ui.add_space(4.0);
        let mut pending = None;
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            if let Some(row) = &board.account {
                permission_board_row(ui, row, true, &mut pending);
            }
            if let Some(row) = &board.desktop {
                ui.separator();
                permission_board_row(ui, row, true, &mut pending);
            }
        });
        ui.add_space(8.0);
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut shown = 0;
                for row in &board.apps {
                    let text = format!("{} {}", row.name, row.detail).to_lowercase();
                    if !needle.is_empty() && !text.contains(&needle) {
                        continue;
                    }
                    if shown > 0 {
                        ui.separator();
                    }
                    permission_board_row(ui, row, false, &mut pending);
                    shown += 1;
                }
                if shown == 0 {
                    ui.label(RichText::new("No apps match that search.").color(p.muted));
                }
            });
        });
        if let Some(choice) = pending {
            self.permission_pending = Some(choice);
        }
    }

    fn telemetry_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.telemetry_scan).running;
        let mut refresh = false;
        Self::title(
            ui,
            "Telemetry",
            "Advertising ID, diagnostic data, and related privacy switches. Nothing changes until you confirm.",
            |ui| {
                refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
            },
        );
        if !scanning && (refresh || !self.telemetry_loaded) {
            self.start_telemetry();
        }
        ui.horizontal(|ui| {
            if ui.button("Advertising settings").clicked() {
                let _ = shell_open("open", "ms-settings:privacy-general", "");
            }
            if ui.button("Diagnostic settings").clicked() {
                let _ = shell_open("open", "ms-settings:privacy-feedback", "");
            }
        });
        ui.add_space(8.0);
        let scanning = scanning || lock(&self.telemetry_scan).running;
        if scanning {
            let stage = lock(&self.telemetry_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.telemetry.is_empty() {
                return;
            }
        }
        let mut pending = None;
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, item) in self.telemetry.iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 64.0), Sense::hover());
                let (text, action) = rect.split_left_right_at_x(rect.right() - 120.0);
                two_lines(ui, text, &format!("{}  · {}", item.name, item.value), &item.detail);
                cell(ui, action, Layout::right_to_left(Align::Center), |ui| {
                    ui.push_id(&item.id, |ui| {
                        if item.locked {
                            ui.label(RichText::new("Locked").color(p.muted)).on_hover_text(&item.lock_reason);
                        } else {
                            let label = match item.kind {
                                telemetry::Kind::Diagnostic => {
                                    if item.on { "Use required" } else { "Use optional" }
                                }
                                _ => {
                                    if item.on { "Turn off" } else { "Turn on" }
                                }
                            };
                            if ui.button(label).clicked() {
                                pending = Some((item.clone(), !item.on));
                            }
                        }
                    });
                });
            }
        });
        if let Some(choice) = pending {
            self.telemetry_pending = Some(choice);
        }
    }

    fn services_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.service_scan).running;
        let mut refresh = false;
        Self::title(ui, "Services", "Disable only services you do not need. Windows services stay protected.", |ui| {
            refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
        });
        if !scanning && (refresh || !self.service_loaded) {
            self.start_services();
        }
        ui.add(TextEdit::singleline(&mut self.service_search).hint_text("Search services").desired_width(260.0));
        ui.add_space(8.0);
        let scanning = scanning || lock(&self.service_scan).running;
        if scanning {
            let stage = lock(&self.service_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.services.is_empty() {
                return;
            }
        } else if self.service_loaded {
            ui.label(RichText::new(format!("Found {} services.", self.services.len())).color(p.muted));
        }
        let needle = self.service_search.trim().to_lowercase();
        let mut pending = None;
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut shown = 0;
                for item in &self.services {
                    let text = format!("{} {}", item.display, item.name).to_lowercase();
                    if !needle.is_empty() && !text.contains(&needle) {
                        continue;
                    }
                    if shown > 0 {
                        ui.separator();
                    }
                    shown += 1;
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), Sense::hover());
                    let (rest, button) = rect.split_left_right_at_x(rect.right() - 100.0);
                    let (text, risk) = rest.split_left_right_at_x(rest.right() - 90.0);
                    two_lines(ui, text, &item.display, &format!("{}  {}", item.name, services::start_text(item)));
                    cell(ui, risk, Layout::left_to_right(Align::Center), |ui| {
                        let color = match item.risk {
                            Risk::Low => p.muted,
                            Risk::Medium => p.warn,
                            Risk::High => p.danger,
                        };
                        ui.label(RichText::new(item.risk.label()).small().color(color)).on_hover_text(&item.path);
                    });
                    cell(ui, button, Layout::right_to_left(Align::Center), |ui| {
                        if item.locked {
                            ui.label(RichText::new("Protected").small().color(p.muted));
                        } else if item.disabled() {
                            if ui.button("Enable").clicked() {
                                pending = Some((item.clone(), false));
                            }
                        } else if ui.button("Disable").clicked() {
                            pending = Some((item.clone(), true));
                        }
                    });
                }
            });
        });
        if let Some(choice) = pending {
            self.service_pending = Some(choice);
        }
    }

    fn power_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        Self::title(ui, "Power and appearance", "Change the power plan or visual effects. Nothing changes until you confirm.", |_| {});
        if self.power_plans.is_empty() {
            self.power_plans = perf::power_plans();
        }
        if self.privacy_for != Some(Page::Power) {
            self.privacy = power_suggestions(&self.power_plans);
            self.privacy_for = Some(Page::Power);
        }
        let (effects, animation, transparency) = perf::current_effects();
        ui.label(RichText::new(format!(
            "UI effects {}, animations {}, transparency {}.",
            on_off(effects),
            on_off(animation),
            on_off(transparency)
        )).color(p.muted));
        ui.add_space(8.0);
        ui.label(strong("Power plans", 15.0));
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, item) in self.privacy.iter_mut().filter(|s| s.id.starts_with("power:")).enumerate() {
                if i > 0 {
                    ui.separator();
                }
                item_row(ui, item, false);
            }
        });
        ui.add_space(12.0);
        ui.label(strong("Visual effects", 15.0));
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut first = true;
            for item in self.privacy.iter_mut().filter(|s| s.id.starts_with("visual:")) {
                if !first {
                    ui.separator();
                }
                first = false;
                item_row(ui, item, false);
            }
        });
    }
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn power_suggestions(plans: &[PowerPlan]) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for plan in plans {
        out.push(Suggestion {
            id: format!("power:{}", plan.id),
            title: plan.name.clone(),
            path: PathBuf::from(&plan.id),
            detail: if plan.active { "Currently active.".into() } else { "Switch to this power plan.".into() },
            size: 0,
            risk: Risk::Low,
            section: Section::Windows,
            options: if plan.active { Vec::new() } else { vec![Action::SetPowerPlan] },
            action: Action::SetPowerPlan,
            selected: false,
            contents_only: true,
            prefix: None,
            min_age_hours: 0,
            link: false,
        });
    }
    for (id, title, detail) in [
        ("visual:appearance", "Best appearance", "Turns UI effects, animations, and transparency on."),
        ("visual:performance", "Best performance", "Turns UI effects, animations, and transparency off."),
    ] {
        out.push(Suggestion {
            id: id.into(),
            title: title.into(),
            path: PathBuf::from(id),
            detail: detail.into(),
            size: 0,
            risk: Risk::Low,
            section: Section::Windows,
            options: vec![Action::SetVisualFx],
            action: Action::SetVisualFx,
            selected: false,
            contents_only: true,
            prefix: None,
            min_age_hours: 0,
            link: false,
        });
    }
    out
}

// ---- Settings ----------------------------------------------------------------------------

impl App {
    fn settings_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        Self::title(ui, "Settings", "Scheduled cleanup can only clear caches you opt in. It never deletes, moves, or empties the Recycle Bin.", |_| {});
        let mut dirty = false;
        card(ui, |ui| {
            dirty |= ui.checkbox(&mut self.settings.dry_run, "Dry run: show what would happen, change nothing").changed();
            dirty |= ui.checkbox(&mut self.settings.scheduled, "Run scheduled cache cleanup").changed();
            dirty |= ui.checkbox(&mut self.settings.daily, "Once a day").changed();
            dirty |= ui.checkbox(&mut self.settings.when_low, "When the selected drive has less than 15 GB free").changed();
            ui.label(RichText::new(format!("Scheduled drive: {}:", self.settings.drive)).color(p.muted));
            if ui.button(format!("Use {}:", self.source)).clicked() {
                self.settings.drive = self.source;
                dirty = true;
            }
        });
        ui.add_space(10.0);
        card(ui, |ui| {
            ui.label(strong("Caches allowed in a scheduled run", 14.0));
            let mut ids = schedule::default_ids();
            for item in &self.items {
                if item.section == Section::Browser && item.risk == Risk::Low && !ids.contains(&item.id) {
                    ids.push(item.id.clone());
                }
            }
            for id in ids {
                let mut on = self.settings.cache_ids.iter().any(|c| c == &id);
                if ui.checkbox(&mut on, &id).changed() {
                    if on {
                        self.settings.cache_ids.push(id);
                    } else {
                        self.settings.cache_ids.retain(|c| c != &id);
                    }
                    dirty = true;
                }
            }
        });
        if !self.settings.last_run.is_empty() {
            ui.add_space(10.0);
            ui.label(format!("Last scheduled run: {}  {}", self.settings.last_run, self.settings.last_result));
        }
        ui.add_space(10.0);
        card(ui, |ui| {
            dirty |= ui.checkbox(&mut self.settings.tray_warn, "Warn from the tray when a drive has less than 15 GB free").changed();
            ui.label("Old installers in Downloads older than");
            let mut days = self.settings.installer_days as i32;
            if ui.add(egui::DragValue::new(&mut days).range(1..=365).suffix(" days")).changed() {
                self.settings.installer_days = days as u64;
                dirty = true;
            }
            ui.label("Exclude these folders, one path per line");
            if ui.add(TextEdit::multiline(&mut self.exclude_text).desired_rows(4).desired_width(f32::INFINITY)).changed() {
                self.settings.excludes = self.exclude_text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
                dirty = true;
            }
        });
        if dirty {
            if let Err(e) = schedule::save(&self.settings).and_then(|_| schedule::apply_task(&self.settings)) {
                self.notice = Some(e);
            }
        }
    }
}

// ---- Recover -----------------------------------------------------------------------------

impl App {
    fn recover_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.recover_scan).running;
        let mut scan = false;
        Self::title(ui, "Recover", "Windows leftovers, old installers, empty folders, file types, and disk compact. Nothing changes until you confirm.", |ui| {
            scan = ui.add_enabled(!scanning, egui::Button::new("Scan")).clicked();
        });
        let mut kind_changed = false;
        ui.horizontal(|ui| {
            ui.label("Show");
            for kind in [
                crate::recover::FileKind::Video,
                crate::recover::FileKind::Iso,
                crate::recover::FileKind::Archive,
                crate::recover::FileKind::Installer,
            ] {
                if ui.selectable_value(&mut self.recover_kind, kind, kind.label()).changed() {
                    kind_changed = true;
                }
            }
        });
        if scan || (kind_changed && !self.recover.is_empty() && !scanning) {
            self.start_recover();
        }
        if scanning || lock(&self.recover_scan).running {
            let stage = lock(&self.recover_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.recover.is_empty() {
                return;
            }
        } else if self.recover.is_empty() {
            ui.label(RichText::new("Scan to look for recoverable space on this drive.").color(p.muted));
            return;
        }
        let can_move = self.drives.iter().any(|d| d.letter != self.source);
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, item) in self.recover.iter_mut().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    item_row(ui, item, can_move);
                }
            });
        });
    }
}

// ---- Watch -------------------------------------------------------------------------------

impl App {
    fn watch_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.leftover_scan).running;
        let mut refresh = false;
        Self::title(ui, "Watch", "Folders that grew, leftover install folders, and interrupted moves.", |ui| {
            refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh leftovers")).clicked();
        });
        if !scanning && (refresh || !self.watch_loaded) {
            self.start_leftovers();
        }
        let index_ready = {
            let index = lock(&self.index);
            index.sizes.is_some() && !index.running
        };
        if !index_ready && !lock(&self.index).running {
            self.start_index();
        }
        let scanning = scanning || lock(&self.leftover_scan).running;
        if scanning {
            let stage = lock(&self.leftover_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
        } else if self.watch_loaded {
            let n = self.watch_leftovers.len();
            let text = if n == 0 {
                "Checked install folders. No leftover folders stood out.".into()
            } else if n == 1 {
                "Found 1 leftover folder.".into()
            } else {
                format!("Found {n} leftover folders.")
            };
            ui.label(RichText::new(text).color(p.muted));
        }
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.label(strong("Grew since the last scan", 15.0));
            if lock(&self.index).running {
                ui.label(RichText::new("Measuring folders on this drive…").color(p.muted));
            } else if self.drive_growth.is_empty() && self.watch_growth.is_empty() {
                ui.label(RichText::new("No folder grew by more than 8 MB since the last scan.").color(p.muted));
            } else {
                card(ui, |ui| {
                    for g in self.drive_growth.iter().chain(self.watch_growth.iter()) {
                        ui.label(format!("{}  {} → {}", g.title, human(g.before), human(g.after)));
                        ui.label(RichText::new(g.path.display().to_string()).small().color(p.muted));
                    }
                });
            }
            ui.add_space(12.0);
            ui.label(strong("Possible leftovers after uninstall", 15.0));
            if self.watch_leftovers.is_empty() {
                ui.label(RichText::new("No leftover folders stood out.").color(p.muted));
            } else {
                let can_move = self.drives.iter().any(|d| d.letter != self.source);
                card(ui, |ui| {
                    for (i, item) in self.watch_leftovers.iter_mut().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        item_row(ui, item, can_move);
                    }
                });
                if ui.button("Review selected leftovers").clicked() {
                    let chosen: Vec<_> = self.watch_leftovers.iter().filter(|i| i.selected).cloned().collect();
                    if !chosen.is_empty() {
                        self.review(chosen);
                    }
                }
            }
            ui.add_space(12.0);
            ui.label(strong("Interrupted moves", 15.0));
            if self.interrupted.is_empty() {
                ui.label(RichText::new("No interrupted moves.").color(p.muted));
            } else {
                for item in self.interrupted.clone() {
                    card(ui, |ui| {
                        ui.label(strong(&item.title, 14.0));
                        ui.label(RichText::new(item.aside.display().to_string()).small().color(p.muted));
                        ui.horizontal(|ui| {
                            if ui.button("Put original back").clicked() {
                                self.repair_pending = Some((item.clone(), true));
                            }
                            if ui.button("Finish move").clicked() {
                                self.repair_pending = Some((item.clone(), false));
                            }
                        });
                    });
                }
            }
        });
    }
}

// ---- Dialogs -----------------------------------------------------------------------------

fn dialog(ctx: &egui::Context, id: &str, add: impl FnOnce(&mut Ui)) -> bool {
    let frame = Frame::window(&ctx.style()).inner_margin(Margin::same(24));
    Modal::new(Id::new(id))
        .frame(frame)
        .show(ctx, |ui| {
            ui.set_width(540.0);
            add(ui)
        })
        .should_close()
}

fn buttons(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.add_space(12.0);
    let size = egui::vec2(ui.available_width(), 32.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let mut child = ui.new_child(UiBuilder::new().max_rect(rect).layout(Layout::right_to_left(Align::Center)));
    add(&mut child);
}

impl App {
    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        if self.pending.is_empty() || self.job_open {
            return;
        }
        let items = self.pending.clone();
        let of = |a: Action| items.iter().filter(move |i| i.action == a);
        let sum = |a: Action| of(a).map(|i| i.size).sum::<u64>();
        let moving = of(Action::Move).count() > 0;
        let can_redirect = of(Action::Clean).any(|i| cache_variable(&i.id).is_some());
        let can_link = of(Action::Move).any(|i| i.link);
        let permanent = of(Action::Delete).chain(of(Action::EmptyBin)).chain(of(Action::DismCleanup)).count() > 0;
        let only = |a: Action| items.iter().all(|i| i.action == a);
        let (mut go, mut cancel) = (false, false);

        let closed = dialog(ctx, "confirm", |ui| {
            let p = palette(ui);
            ui.label(strong("Review changes", 20.0));
            if self.settings.dry_run {
                ui.label(RichText::new("Dry run is on. Nothing will be changed.").color(p.warn));
            }
            ScrollArea::vertical().max_height(300.0).show(ui, |ui| {
                for (action, title, note) in [
                    (Action::Clean, "Clear caches", ""),
                    (Action::Move, "Move to another drive", ""),
                    (Action::Recycle, "Send to the Recycle Bin", "The drive gets this space back when you empty the bin."),
                    (Action::Delete, "Delete permanently", ""),
                    (Action::EmptyBin, "Empty the Recycle Bin", ""),
                    (Action::HibernateOff, "Turn off hibernation", ""),
                    (Action::DismCleanup, "Clean WinSxS with DISM", "Needs administrator rights. Some updates may no longer uninstall."),
                    (Action::Compact, "Compact WSL or Docker disks", "Close WSL and Docker first."),
                    (Action::ClearClipboard, "Clear the clipboard", ""),
                    (Action::SetPowerPlan, "Change the power plan", ""),
                    (Action::SetVisualFx, "Change visual effects", ""),
                ] {
                    if of(action).count() == 0 {
                        continue;
                    }
                    ui.add_space(6.0);
                    let head = strong(format!("{title}: {}", human(sum(action))), 14.0);
                    ui.label(if action == Action::Delete { head.color(p.danger) } else { head });
                    if !note.is_empty() {
                        ui.label(RichText::new(note).small().color(p.muted));
                    }
                    for i in of(action) {
                        let warn = i.section == Section::Folder && !i.detail.is_empty();
                        let text = format!("{}  {}", i.title, human(i.size));
                        ui.add(Label::new(RichText::new(text).color(p.muted)).truncate())
                            .on_hover_text(i.path.display().to_string());
                        if warn {
                            ui.label(RichText::new(&i.detail).small().color(p.warn));
                        }
                    }
                }
            });
            ui.separator();
            if moving || can_redirect {
                ui.horizontal(|ui| {
                    ui.label("Move to");
                    let shown = self.dest.map_or("No other drive".into(), |d| format!("{d}:"));
                    ComboBox::from_id_salt("dest").width(200.0).selected_text(shown).show_ui(ui, |ui| {
                        for d in self.drives.iter().filter(|d| d.letter != self.source) {
                            let text = format!("{}:  {} free", d.letter, human(d.free));
                            ui.selectable_value(&mut self.dest, Some(d.letter), text);
                        }
                    });
                });
            }
            if can_link {
                ui.checkbox(&mut self.link, "Leave a link at the old location").on_hover_text(
                    "Uses no real space on the original drive. Shortcuts and tools that remember the old path keep working, and anything saved there lands on the new drive.",
                );
            }
            if can_redirect && self.dest.is_some() {
                ui.checkbox(&mut self.redirect_caches, "Keep these caches on the other drive from now on");
            }
            if permanent {
                ui.checkbox(&mut self.acknowledged, "I understand this can't be undone");
            }
            buttons(ui, |ui| {
                let ready = (!permanent || self.acknowledged) && (!moving || self.dest.is_some());
                go = if only(Action::Delete) {
                    theme::danger(ui, ready, "Delete permanently").clicked()
                } else {
                    let text = if only(Action::Move) {
                        "Move"
                    } else if only(Action::Recycle) {
                        "Send to Recycle Bin"
                    } else if only(Action::Clean) {
                        "Clear caches"
                    } else {
                        "Apply changes"
                    };
                    theme::primary(ui, ready, text).clicked()
                };
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            self.launch_job();
        } else if cancel || closed {
            self.pending.clear();
        }
    }

    fn uninstall_dialog(&mut self, ctx: &egui::Context) {
        let Some(app) = self.removing.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "uninstall", |ui| {
            ui.label(strong(format!("Uninstall {}?", app.name), 20.0));
            ui.label("Its own uninstaller will open. When it finishes, click Scan leftovers. Nothing is removed until you review it.");
            buttons(ui, |ui| {
                go = theme::primary(ui, true, "Open uninstaller").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = apps::uninstall(&app) {
                self.notice = Some(e);
            } else {
                self.last_uninstalled = Some(app);
                self.app_leftovers.clear();
                self.app_leftover_scanned = false;
                self.notice = Some("When the uninstaller finishes, click Scan leftovers.".into());
            }
        }
        if go || cancel || closed {
            self.removing = None;
        }
    }

    fn listing_dialog(&mut self, ctx: &egui::Context) {
        let Some(app) = self.listing_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "listing", |ui| {
            ui.label(strong(format!("Remove the listing for {}?", app.name), 20.0));
            if let Some(reason) = &app.broken {
                ui.label(reason);
            }
            ui.label("This removes only this broken uninstall entry. DiskWise keeps a backup, and History can put it back. Files are not deleted.");
            if app.hive_machine && !self.admin {
                ui.label("Removing a system listing needs administrator rights.");
            }
            buttons(ui, |ui| {
                go = theme::primary(ui, true, "Remove listing").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = apps::remove_listing(&app) {
                self.notice = Some(e);
            } else {
                self.history = history::load();
                {
                    let mut apps = lock(&self.apps);
                    apps.apps.retain(|listed| {
                        listed.key_name != app.key_name || listed.hive_machine != app.hive_machine || listed.wow64 != app.wow64
                    });
                    apps.generation = apps.generation.wrapping_add(1);
                }
                self.apps_view_key = None;
            }
        }
        if go || cancel || closed {
            self.listing_pending = None;
        }
    }

    fn undo_dialog(&mut self, ctx: &egui::Context) {
        let Some(e) = self.undoing.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "undo", |ui| {
            ui.label(strong(format!("Undo {}?", e.title), 20.0));
            if e.action == Action::Move {
                ui.label(format!("This moves {} back to its original location and restores the settings that were changed.", human(e.size)));
                ui.label("Close programs that use it first.");
            } else if e.action == Action::StartupOff {
                ui.label("This turns the startup item back on.");
            } else if e.action == Action::ServiceOff {
                ui.label("This restores the service's previous start type.");
            } else if e.action == Action::RemoveListing {
                ui.label("This puts the uninstall listing back in Windows.");
            } else if matches!(e.action, Action::PermissionAllow | Action::PermissionDeny | Action::PermissionAsk) {
                ui.label("This puts the previous camera, microphone, location, or notification setting back.");
            } else if matches!(e.action, Action::PrivacyOn | Action::PrivacyOff) {
                ui.label("This puts the previous advertising ID or diagnostic privacy switch back.");
            } else if e.action == Action::DeviceForget {
                ui.label("This saves the Wi-Fi network again. The password stays hidden.");
            } else if matches!(e.action, Action::FeatureOn | Action::FeatureOff) {
                ui.label("This puts the optional feature back to its previous state. Windows may ask for a restart.");
            } else {
                ui.label("New cache files will go to their original location again. Cleared files are not restored.");
            }
            buttons(ui, |ui| {
                go = theme::primary(ui, true, "Undo").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            self.open_job();
            let job = self.job.clone();
            thread::spawn(move || run_undo(job, e));
        }
        if go || cancel || closed {
            self.undoing = None;
        }
    }

    fn job_dialog(&mut self, ctx: &egui::Context) {
        if !self.job_open {
            return;
        }
        let job = lock(&self.job).clone();
        let mut close = false;
        dialog(ctx, "job", |ui| {
            let p = palette(ui);
            if job.running {
                ui.label(strong("Working", 20.0));
                ui.add(Label::new(RichText::new(&job.current).color(p.muted)).truncate());
                bar(ui, ui.available_width(), 6.0, job.done as f32 / job.total.max(1) as f32, p.accent);
            } else {
                let t = &job.totals;
                ui.label(strong(if t.errors > 0 { "Finished with problems" } else { "Finished" }, 20.0));
                if t.freed > 0 {
                    ui.label(format!("{} freed on {}:", human(t.freed), self.source));
                }
                if t.recycled > 0 {
                    ui.label(format!("{} in the Recycle Bin. Empty it to get the space back.", human(t.recycled)));
                }
                if t.skipped > 0 {
                    ui.label(RichText::new(format!("{} files in use were left alone.", t.skipped)).color(p.muted));
                    if ui.button("Find locking apps").clicked() {
                        if let Some(path) = job.skipped_paths.first().cloned() {
                            self.open_locks(path);
                        } else {
                            self.page = Page::Locks;
                        }
                        close = true;
                    }
                }
            }
            if !job.log.is_empty() {
                ui.separator();
                ScrollArea::vertical().max_height(260.0).stick_to_bottom(true).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    for line in &job.log {
                        let color = match line.level {
                            Level::Error => p.danger,
                            Level::Warn => p.warn,
                            Level::Ok => p.text,
                            Level::Info => p.muted,
                        };
                        ui.label(RichText::new(&line.message).color(color));
                    }
                });
            }
            buttons(ui, |ui| {
                if job.running {
                    let text = if job.cancel { "Cancelling…" } else { "Cancel" };
                    if ui.add_enabled(!job.cancel, egui::Button::new(text)).clicked() {
                        lock(&self.job).cancel = true;
                    }
                } else {
                    close = theme::primary(ui, true, "Close").clicked();
                }
            });
        });
        if close {
            self.job_open = false;
        }
    }

    fn locks_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let running = lock(&self.lock_scan).running;
        let mut check = false;
        Self::title(ui, "Locks", "See which app has a file open. Closing an app needs a confirm.", |ui| {
            check = ui.add_enabled(!running, egui::Button::new("Check")).clicked();
        });
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut self.lock_path)
                    .hint_text(r"C:\Users\...\file.txt")
                    .desired_width(ui.available_width() - 8.0)
                    .margin(Margin::symmetric(8, 6)),
            );
        });
        ui.label(
            RichText::new("Shows apps that have files open. A folder used only as a working directory may not appear.")
                .small()
                .color(p.muted),
        );
        if check {
            self.start_lock_scan();
        }
        if running {
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(RichText::new("Checking which apps have this open").color(p.muted));
            });
            return;
        }
        if let Some(error) = &self.lock_error {
            ui.add_space(8.0);
            ui.label(RichText::new(error).color(p.danger));
            return;
        }
        if self.lock_path.trim().is_empty() {
            return;
        }
        ui.add_space(8.0);
        if self.lock_holders.is_empty() {
            ui.label("No app is holding this open.");
            return;
        }
        if self.lock_truncated {
            ui.label(RichText::new("Checked the first 300 files in that folder.").small().color(p.muted));
        }
        let mut pending = None;
        card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, holder) in self.lock_holders.iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), Sense::hover());
                let (rest, button) = rect.split_left_right_at_x(rect.right() - 100.0);
                two_lines(ui, rest, &holder.name, &format!("{}  PID {}", holder.kind, holder.pid));
                cell(ui, button, Layout::right_to_left(Align::Center), |ui| {
                    if holder.critical {
                        ui.label(RichText::new("Protected").small().color(p.muted))
                            .on_hover_text("Windows, Explorer, and DiskWise stay protected.");
                    } else if ui.button("Close").clicked() {
                        pending = Some(holder.clone());
                    }
                });
            }
        });
        if let Some(holder) = pending {
            self.lock_pending = Some(holder);
        }
    }

    fn lock_dialog(&mut self, ctx: &egui::Context) {
        let Some(holder) = self.lock_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "lock", |ui| {
            ui.label(strong(format!("Close {}?", holder.name), 20.0));
            if !holder.path.is_empty() {
                ui.label(RichText::new(&holder.path).small());
            }
            ui.label("Unsaved work in that app can be lost. DiskWise will ask it to close, then force it only if it stays open.");
            buttons(ui, |ui| {
                go = theme::primary(ui, true, "Close app").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = locks::close_holder(&holder) {
                self.notice = Some(e);
            }
            self.start_lock_scan();
        }
        if go || cancel || closed {
            self.lock_pending = None;
        }
    }

    fn startup_dialog(&mut self, ctx: &egui::Context) {
        let Some((item, disable)) = self.startup_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "startup", |ui| {
            let verb = if disable { "Disable" } else { "Enable" };
            ui.label(strong(format!("{verb} {}?", item.name), 20.0));
            ui.label(&item.command);
            if item.risk == Risk::High {
                ui.label("This looks like a Windows or Microsoft item. Disable it only if you know you do not need it.");
            }
            if item.group == startup::StartupGroup::Explorer {
                ui.label("Explorer loads this add-on. A disable can be undone from History.");
            }
            buttons(ui, |ui| {
                go = theme::primary(ui, true, verb).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            let result = if disable { startup::disable(&item) } else { startup::enable(&item) };
            if let Err(e) = result {
                self.notice = Some(e);
            }
            self.startup_loaded = false;
            self.history = history::load();
        }
        if go || cancel || closed {
            self.startup_pending = None;
        }
    }

    fn service_dialog(&mut self, ctx: &egui::Context) {
        let Some((item, disable)) = self.service_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "service", |ui| {
            let verb = if disable { "Disable" } else { "Enable" };
            ui.label(strong(format!("{verb} {}?", item.display), 20.0));
            ui.label(&item.name);
            ui.label(RichText::new(&item.path).small());
            if item.risk != Risk::Low {
                ui.label("This may be used by Windows or another app. Change it only if you know you do not need it.");
            }
            if disable {
                ui.label("The service stays installed. DiskWise only changes its start type, and History can undo that.");
            }
            buttons(ui, |ui| {
                go = theme::primary(ui, true, verb).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            let result = if disable { services::disable(&item) } else { services::enable(&item) };
            if let Err(e) = result {
                self.notice = Some(e);
            }
            self.service_loaded = false;
            self.history = history::load();
        }
        if go || cancel || closed {
            self.service_pending = None;
        }
    }

    fn permission_dialog(&mut self, ctx: &egui::Context) {
        let Some((item, want)) = self.permission_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "permission", |ui| {
            let verb = want.label();
            ui.label(strong(format!("{verb} {} for {}?", item.capability.label(), item.name), 20.0));
            ui.label(format!("{} · {}", item.capability.label(), item.detail));
            ui.label("History can undo this change.");
            if item.capability == permissions::Capability::Location {
                ui.label("Location is also controlled for this whole PC. If Windows has it off, DiskWise leaves it locked.");
            }
            buttons(ui, |ui| {
                go = theme::primary(ui, true, verb).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = permissions::set_access(&item, want, self.settings.dry_run) {
                self.notice = Some(e);
            } else if self.settings.dry_run {
                self.notice = Some("Dry run: the permission was not changed.".into());
            }
            self.permission_loaded = false;
            self.history = history::load();
        }
        if go || cancel || closed {
            self.permission_pending = None;
        }
    }

    fn telemetry_dialog(&mut self, ctx: &egui::Context) {
        let Some((item, on)) = self.telemetry_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "telemetry", |ui| {
            let verb = match item.kind {
                telemetry::Kind::Diagnostic => {
                    if on { "Send optional diagnostic data" } else { "Send required diagnostic data only" }
                }
                _ => {
                    if on { "Turn on" } else { "Turn off" }
                }
            };
            ui.label(strong(format!("{verb} {}?", item.name), 20.0));
            ui.label(&item.detail);
            ui.label("History can undo this change.");
            buttons(ui, |ui| {
                go = theme::primary(ui, true, "Confirm").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = telemetry::set_on(&item, on, self.settings.dry_run) {
                self.notice = Some(e);
            } else if self.settings.dry_run {
                self.notice = Some("Dry run: the privacy switch was not changed.".into());
            }
            self.telemetry_loaded = false;
            self.history = history::load();
        }
        if go || cancel || closed {
            self.telemetry_pending = None;
        }
    }

    fn devices_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.device_scan).running;
        let mut refresh = false;
        Self::title(
            ui,
            "Wi-Fi and USB",
            "Saved networks and USB devices this PC has seen. Passwords stay hidden. Nothing changes until you confirm.",
            |ui| {
                refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
            },
        );
        if !scanning && (refresh || !self.device_loaded) {
            self.start_devices();
        }
        ui.horizontal(|ui| {
            if ui.button("Wi-Fi settings").clicked() {
                let _ = shell_open("open", "ms-settings:network-wifi", "");
            }
        });
        ui.add_space(8.0);
        ui.add(TextEdit::singleline(&mut self.device_search).hint_text("Search networks and devices").desired_width(280.0));
        ui.add_space(8.0);
        let scanning = scanning || lock(&self.device_scan).running;
        if scanning {
            let stage = lock(&self.device_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.devices.is_empty() {
                return;
            }
        } else if self.device_loaded {
            ui.label(RichText::new(format!("Found {} items.", self.devices.len())).color(p.muted));
        }
        let needle = self.device_search.trim().to_lowercase();
        let mut pending = None;
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut shown = 0;
                let mut last_kind = None;
                for item in &self.devices {
                    let text = format!("{} {} {}", item.name, item.detail, item.value).to_lowercase();
                    if !needle.is_empty() && !text.contains(&needle) {
                        continue;
                    }
                    if last_kind != Some(item.kind) {
                        if shown > 0 {
                            ui.add_space(8.0);
                        }
                        ui.label(strong(match item.kind {
                            devices::Kind::Wifi => "Wi-Fi",
                            devices::Kind::Usb => "USB",
                        }, 14.0));
                        last_kind = Some(item.kind);
                    } else if shown > 0 {
                        ui.separator();
                    }
                    shown += 1;
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), Sense::hover());
                    let (text, action) = rect.split_left_right_at_x(rect.right() - 120.0);
                    two_lines(ui, text, &format!("{}  · {}", item.name, item.value), &item.detail);
                    cell(ui, action, Layout::right_to_left(Align::Center), |ui| {
                        ui.push_id(&item.id, |ui| {
                            if item.locked {
                                ui.label(RichText::new("Locked").color(p.muted)).on_hover_text(&item.lock_reason);
                            } else {
                                let label = match item.kind {
                                    devices::Kind::Wifi => "Forget",
                                    devices::Kind::Usb => "Remove",
                                };
                                if ui.button(label).clicked() {
                                    pending = Some(item.clone());
                                }
                            }
                        });
                    });
                }
            });
        });
        if let Some(choice) = pending {
            self.device_pending = Some(choice);
        }
    }

    fn device_dialog(&mut self, ctx: &egui::Context) {
        let Some(item) = self.device_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "device", |ui| {
            let verb = match item.kind {
                devices::Kind::Wifi => "Forget",
                devices::Kind::Usb => "Remove",
            };
            ui.label(strong(format!("{verb} {}?", item.name), 20.0));
            ui.label(&item.detail);
            match item.kind {
                devices::Kind::Wifi => {
                    ui.label("Windows will remove this saved network. The password is not shown.");
                    if item.connected {
                        ui.label("This PC is using it now, so it will disconnect.");
                    }
                    ui.label("History can put the network back.");
                }
                devices::Kind::Usb => {
                    ui.label("This removes the USB history entry. Plug the device in again if you need it.");
                    ui.label("History cannot put the device record back.");
                }
            }
            buttons(ui, |ui| {
                go = theme::primary(ui, true, verb).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = devices::forget(&item, self.settings.dry_run) {
                self.notice = Some(e);
            } else if self.settings.dry_run {
                self.notice = Some("Dry run: the Wi-Fi or USB history was not changed.".into());
            }
            self.device_loaded = false;
            self.history = history::load();
        }
        if go || cancel || closed {
            self.device_pending = None;
        }
    }

    fn features_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.feature_scan).running;
        let mut refresh = false;
        Self::title(
            ui,
            "Optional features",
            "Turn a feature on or off after you confirm.",
            |ui| {
                refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
            },
        );
        if !scanning && (refresh || !self.feature_loaded) {
            self.start_features();
        }
        ui.horizontal(|ui| {
            if ui.button("Windows optional features").clicked() {
                let _ = shell_open("open", "optionalfeatures.exe", "");
            }
        });
        ui.add_space(8.0);
        ui.add(TextEdit::singleline(&mut self.feature_search).hint_text("Search features").desired_width(280.0));
        ui.add_space(8.0);
        let scanning = scanning || lock(&self.feature_scan).running;
        if scanning {
            let stage = lock(&self.feature_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.features.is_empty() {
                return;
            }
        }
        let needle = self.feature_search.trim().to_lowercase();
        let mut pending = None;
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            card(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut shown = 0;
                for item in &self.features {
                    let text = format!("{} {} {}", item.name, item.feature, item.value).to_lowercase();
                    if !needle.is_empty() && !text.contains(&needle) {
                        continue;
                    }
                    if shown > 0 {
                        ui.separator();
                    }
                    shown += 1;
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), Sense::hover());
                    let (text, action) = rect.split_left_right_at_x(rect.right() - 120.0);
                    cell(ui, text, Layout::left_to_right(Align::Center), |ui| {
                        ui.add(Label::new(strong(format!("{}  · {}", item.name, item.value), 14.0)).truncate());
                    });
                    cell(ui, action, Layout::right_to_left(Align::Center), |ui| {
                        ui.push_id(&item.id, |ui| {
                            let label = if item.on { "Turn off" } else { "Turn on" };
                            let button = ui
                                .add_enabled(!item.locked, egui::Button::new(label))
                                .on_disabled_hover_text(&item.lock_reason);
                            if button.clicked() {
                                pending = Some((item.clone(), !item.on));
                            }
                        });
                    });
                }
            });
        });
        if let Some(choice) = pending {
            self.feature_pending = Some(choice);
        }
    }

    fn feature_dialog(&mut self, ctx: &egui::Context) {
        let Some((item, on)) = self.feature_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "feature", |ui| {
            let verb = if on { "Turn on" } else { "Turn off" };
            ui.label(strong(format!("{verb} {}?", item.name), 20.0));
            ui.label(&item.feature);
            ui.label("Windows may ask for a restart after this change.");
            ui.label("History can undo this change.");
            buttons(ui, |ui| {
                go = theme::primary(ui, true, verb).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            if let Err(e) = optional::set_on(&item, on, self.settings.dry_run) {
                self.notice = Some(e);
            } else if self.settings.dry_run {
                self.notice = Some("Dry run: the optional feature was not changed.".into());
            }
            self.feature_loaded = false;
            self.history = history::load();
        }
        if go || cancel || closed {
            self.feature_pending = None;
        }
    }

    fn reliability_page(&mut self, ui: &mut Ui) {
        let p = palette(ui);
        let scanning = lock(&self.reliability_scan).running;
        let mut refresh = false;
        Self::title(ui, "Reliability", "Last boot, shutdowns, crashes, and disk errors.", |ui| {
            refresh = ui.add_enabled(!scanning, egui::Button::new("Refresh")).clicked();
        });
        if !scanning && (refresh || !self.reliability_loaded) {
            self.start_reliability();
        }
        ui.horizontal(|ui| {
            if ui.button("Reliability Monitor").clicked() {
                let _ = shell_open("open", "perfmon.exe", "/rel");
            }
        });
        ui.add_space(8.0);
        ui.add(TextEdit::singleline(&mut self.reliability_search).hint_text("Search").desired_width(280.0));
        ui.add_space(8.0);
        let scanning = scanning || lock(&self.reliability_scan).running;
        if scanning {
            let stage = lock(&self.reliability_scan).stage.clone();
            ui.label(RichText::new(format!("{stage}…")).color(p.muted));
            ui.spinner();
            if self.reliability.is_empty() {
                return;
            }
        }
        let needle = self.reliability_search.trim().to_lowercase();
        ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            for kind in [
                reliability::Kind::Boot,
                reliability::Kind::Shutdown,
                reliability::Kind::Crash,
                reliability::Kind::Disk,
            ] {
                let rows: Vec<&ReliabilityItem> = self
                    .reliability
                    .iter()
                    .filter(|item| item.kind == kind)
                    .filter(|item| {
                        if needle.is_empty() {
                            return true;
                        }
                        format!("{} {} {}", item.name, item.detail, item.when)
                            .to_lowercase()
                            .contains(&needle)
                    })
                    .collect();
                if !needle.is_empty() && rows.is_empty() {
                    continue;
                }
                ui.label(strong(kind.label(), 14.0));
                ui.add_space(4.0);
                card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 0.0;
                    if rows.is_empty() {
                        ui.label(RichText::new("None found").color(p.muted));
                        return;
                    }
                    for (i, item) in rows.iter().enumerate() {
                        if i > 0 {
                            ui.separator();
                        }
                        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 48.0), Sense::hover());
                        let title = if item.detail.is_empty() || item.kind == reliability::Kind::Disk || item.kind == reliability::Kind::Shutdown {
                            item.name.clone()
                        } else {
                            format!("{}  · {}", item.name, item.detail)
                        };
                        two_lines(ui, rect, &title, &item.when);
                        if !item.detail.is_empty() && (item.kind == reliability::Kind::Disk || item.kind == reliability::Kind::Shutdown) {
                            ui.interact(rect, Id::new(&item.id), Sense::hover()).on_hover_text(&item.detail);
                        }
                    }
                });
                ui.add_space(10.0);
            }
        });
    }

    fn repair_dialog(&mut self, ctx: &egui::Context) {
        let Some((item, restore)) = self.repair_pending.clone() else { return };
        let (mut go, mut cancel) = (false, false);
        let closed = dialog(ctx, "repair", |ui| {
            let verb = if restore { "Put the original back" } else { "Finish the move" };
            ui.label(strong(format!("{verb}?"), 20.0));
            ui.label(&item.title);
            ui.label(item.aside.display().to_string());
            buttons(ui, |ui| {
                go = theme::primary(ui, true, verb).clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if go {
            let result = if restore { crate::repair::restore(&item) } else { crate::repair::finish(&item) };
            if let Err(e) = result {
                self.notice = Some(e);
            }
            self.interrupted = crate::repair::list();
            self.history = history::load();
        }
        if go || cancel || closed {
            self.repair_pending = None;
        }
    }

    fn notice_dialog(&mut self, ctx: &egui::Context) {
        let Some(text) = self.notice.clone() else { return };
        let mut close = false;
        let closed = dialog(ctx, "notice", |ui| {
            ui.label(strong("That didn't work", 20.0));
            ui.label(text);
            buttons(ui, |ui| close = theme::primary(ui, true, "Close").clicked());
        });
        if close || closed {
            self.notice = None;
        }
    }
}
