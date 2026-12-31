#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod apps;
mod brand;
mod browser;
mod dupes;
mod explorer;
mod history;
mod icon;
mod job;
mod locks;
mod model;
mod compact;
mod devices;
mod ntfs;
mod optional;
mod perf;
mod permissions;
mod privacy;
mod recover;
mod reliability;
mod relocate;
mod repair;
mod retarget;
mod scan;
mod schedule;
mod smart;
mod search;
mod services;
mod startup;
mod telemetry;
mod theme;
mod tray;
mod ui;
mod watch;
mod winutil;

use eframe::egui::ViewportBuilder;

fn main() -> eframe::Result<()> {
    brand::migrate_legacy_data();
    tray::start();
    // `diskwise --page "Installed apps"` opens a page directly.
    // `diskwise --scheduled-clean` clears only the caches chosen in Settings.
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--scheduled-clean") {
        std::process::exit(schedule::run_cli());
    }
    let page = args
        .iter()
        .position(|a| a == "--page")
        .and_then(|i| args.get(i + 1))
        .and_then(|name| ui::Page::parse(name))
        .unwrap_or(ui::Page::Overview);
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/diskwise.png"))
        .expect("DiskWise icon");
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default()
            .with_inner_size([1120.0, 760.0])
            .with_min_inner_size([900.0, 560.0])
            .with_title(brand::NAME)
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        brand::NAME,
        options,
        Box::new(move |cc| Ok(Box::new(ui::App::new(&cc.egui_ctx, page)))),
    )
}
