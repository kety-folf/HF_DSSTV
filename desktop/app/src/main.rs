//! `HF_DSSTV`: the desktop app. Reads its own `config.json` (on first run copied from the Python
//! app's file, which is left in place; see `migrate_config`), starts the station thread
//! (sound card + rig) and opens the window. A config that cannot be used is shown in a banner
//! and the station stays off; export and decode still work where they can.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use hfdesk::applog::{install_logger, install_panic_hook, AppLog};
use hfdesk::ui::{HfApp, Startup};
use hfdesk::worker::{spawn_worker_with, Devices, WorkerOptions};
use hfdesk::{theme, uistate};
use hfstation::config::{default_config_path, load_config, migrate_default_config, Migration, StationConfig};
use hfstation::state::default_state_path;
use hftools::cmd_station::check_cfg;
use hftools::live::{Env, RealEnv};

/// The real rig and sound card (on the station thread). The audio is opened after the rig, and
/// a failure closes the rig again; a configured device that is missing is an error (never the
/// default device: the wrong output could key a radio through VOX).
fn open_devices(cfg: &StationConfig) -> Devices {
    let mut rig = RealEnv.make_rig(cfg).map_err(|e| format!("rig: {e}"))?;
    match RealEnv.make_audio(cfg) {
        Ok(audio) => Ok((audio, rig)),
        Err(e) => {
            rig.close();
            Err(format!("sound card: {e}"))
        }
    }
}

fn main() {
    let cfg_path = default_config_path();
    let dir = cfg_path.parent().map(std::path::Path::to_path_buf).unwrap_or_default();
    let log = AppLog::new(Some(dir.join("desktop.log")));
    install_panic_hook(log.clone());
    install_logger(log.clone());

    let ui_path = uistate::path_beside(&cfg_path);
    let ui_state = uistate::load(&ui_path);
    // first run: copy the Python app's settings before anything else reads the config
    let migrated = migrate_default_config();
    match &migrated {
        Ok(Migration::Copied { from, to, dropped }) => {
            log.persist(&format!("copied the settings from {} to {} (the old file is kept)", from.display(), to.display()));
            for d in dropped {
                log.persist(&format!("settings copy: {d} (not carried over)"));
            }
        }
        Ok(_) => {}
        Err(e) => log.persist(e),
    }
    let (cfg, cfg_warnings) = match migrated.and_then(|_| load_config(Some(&cfg_path))) {
        Ok((c, w)) => match check_cfg(&c) {
            Ok(()) => (Ok(c), w),
            Err(e) => (Err(e), w),
        },
        Err(e) => (Err(e), Vec::new()),
    };
    let worker = cfg.as_ref().ok().map(|c| {
        spawn_worker_with(c.clone(), open_devices, WorkerOptions { state_path: Some(default_state_path()) })
    });

    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("HF DSSTV")
        // Wayland app id / X11 WM_CLASS: matches hf-dsstv.desktop so the menu entry owns the window
        .with_app_id("hf-dsstv")
        .with_inner_size([1280.0, 860.0])
        .with_min_inner_size([900.0, 600.0]);
    if let Some(g) = ui_state.window {
        viewport = viewport.with_inner_size([g.w, g.h]).with_position([g.x, g.y]);
    }
    let options = eframe::NativeOptions { viewport, persist_window: false, ..Default::default() };
    // a config fixed in Settings starts the station (when the file was unusable at startup)
    let spawn: hfdesk::ui::Spawner =
        Box::new(|c| spawn_worker_with(c, open_devices, WorkerOptions { state_path: Some(default_state_path()) }));
    let startup = Startup { cfg_path, cfg, cfg_warnings, ui_path, ui_state, log: log.clone(), spawn: Some(spawn) };
    let r = eframe::run_native(
        "HF DSSTV",
        options,
        Box::new(move |cc| {
            theme::install(&cc.egui_ctx);
            Ok(Box::new(HfApp::new(startup, worker)))
        }),
    );
    if let Err(e) = r {
        // the worker (if any) was dropped with the closure: the station is shut down
        log.persist(&format!("could not open the window: {e}"));
        eprintln!("HF DSSTV: could not open the window: {e}");
        std::process::exit(1);
    }
}
