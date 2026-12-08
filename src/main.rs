#![cfg_attr(not(test), windows_subsystem = "windows")]

mod assets;
mod autostart;
mod config;
mod dns_relay;
mod elevate;
mod engine;
mod net_tweaks;
mod probe;
mod qbit;
mod supervisor;
mod tray;
mod tuner;
mod ui;

use assets::AssetStore;
use autostart::{disable_autostart, enable_autostart};
use config::{AppPaths, Config};
use elevate::{is_elevated, relaunch_elevated, to_wide, SingleInstanceMutex};
use probe::run_full_probe;
use qbit::apply_qbit_optimization;
use std::env;
use std::ptr;
use std::time::Duration;
use supervisor::{spawn_supervisor, SupervisorCmd};
use tray::{create_tray_window, run_tray_loop, WM_SUPERVISOR_NOTIFY};
use ui::{create_main_window, GdiPlusGuard};
use windows_sys::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    FindWindowW, MessageBoxW, PostMessageW, SetForegroundWindow, ShowWindow, MB_ICONERROR, MB_OK,
    SW_SHOW,
};

fn show_fatal_error(msg: &str) {
    attach_parent_console_if_cli();
    eprintln!("{msg}");
    unsafe {
        let text = to_wide(msg);
        let cap = to_wide("Sidestep-GT Error");
        MessageBoxW(ptr::null_mut(), text.as_ptr(), cap.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

fn attach_parent_console_if_cli() {
    unsafe {
        let _ = AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    let force_portable = args.iter().any(|a| a == "--portable");
    let auto_connect = args.iter().any(|a| a == "--autoconnect");
    let start_minimized = args.iter().any(|a| a == "--minimized");

    if args.iter().any(|a| a == "--help" || a == "-h") {
        attach_parent_console_if_cli();
        println!(
            "Sidestep-GT\nFlags:\n  --portable              Store config/bin next to exe\n  --minimized             Start hidden in the system tray\n  --autoconnect           Connect immediately on startup\n  --probe-only            Run TLS/STUN/Torrent probes and exit\n  --optimize-qbit         Apply qBittorrent encryption/port settings\n  --install-autostart     Register elevated Task Scheduler logon entry\n  --uninstall-autostart   Remove Task Scheduler logon entry"
        );
        return;
    }

    let paths = AppPaths::resolve(force_portable);

    if args.iter().any(|a| a == "--probe-only") {
        attach_parent_console_if_cli();
        let cfg = Config::load_or_default_readonly(&paths.config_path);
        let report = run_full_probe(&cfg.targets, Duration::from_secs(3));
        println!("{}", report.summary());
        return;
    }

    let cfg = match Config::load_or_create(&paths.config_path) {
        Ok(c) => c,
        Err(e) => {
            attach_parent_console_if_cli();
            eprintln!("Config error: {e}");
            std::process::exit(1);
        }
    };

    if args.iter().any(|a| a == "--optimize-qbit") {
        attach_parent_console_if_cli();
        match apply_qbit_optimization(cfg.qbit_port) {
            Ok(msg) => println!("{msg}"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|a| a == "--install-autostart") {
        attach_parent_console_if_cli();
        if let Err(e) = enable_autostart(paths.portable) {
            eprintln!("{e}");
            std::process::exit(1);
        }
        println!("Autostart installed.");
        return;
    }

    if args.iter().any(|a| a == "--uninstall-autostart") {
        attach_parent_console_if_cli();
        if let Err(e) = disable_autostart() {
            eprintln!("{e}");
            std::process::exit(1);
        }
        println!("Autostart removed.");
        return;
    }

    // WinTUN / WinDivert require Administrator privileges.
    if !is_elevated() && !args.iter().any(|a| a == "--elevated") {
        let _ = relaunch_elevated(&args);
        return;
    }

    let Ok(Some(_mutex)) = SingleInstanceMutex::acquire("Local\\SidestepGT_Mutex") else {
        unsafe {
            let cls = to_wide("SidestepGTMainWindow");
            let existing = FindWindowW(cls.as_ptr(), ptr::null());
            if !existing.is_null() {
                ShowWindow(existing, SW_SHOW);
                SetForegroundWindow(existing);
            }
        }
        return;
    };

    dns_relay::recover_stale_dns_backup(&paths.data_dir);

    let assets = AssetStore::new(paths.bin_dir.clone());
    if let Err(e) = assets.extract_all() {
        show_fatal_error(&format!("Asset extraction error: {e}"));
        std::process::exit(1);
    }

    let _gdip = match GdiPlusGuard::init() {
        Ok(g) => g,
        Err(e) => {
            show_fatal_error(&e);
            std::process::exit(1);
        }
    };

    let tray_hwnd = match create_tray_window() {
        Ok(h) => h,
        Err(e) => {
            show_fatal_error(&e);
            std::process::exit(1);
        }
    };

    let tray_hwnd_raw = tray_hwnd as isize;
    let (tx, snapshot, cancel_tuning, sup_handle) =
        spawn_supervisor(cfg.clone(), paths.clone(), assets, auto_connect, move || {
            unsafe {
                PostMessageW(tray_hwnd_raw as _, WM_SUPERVISOR_NOTIFY, 0, 0);
            }
        });

    let main_hwnd = match create_main_window(
        tx.clone(),
        snapshot.clone(),
        cancel_tuning.clone(),
        paths.clone(),
        cfg.qbit_port,
        tray_hwnd,
        start_minimized,
    ) {
        Ok(h) => h,
        Err(e) => {
            show_fatal_error(&e);
            std::process::exit(1);
        }
    };

    run_tray_loop(
        tray_hwnd,
        main_hwnd,
        tx.clone(),
        snapshot,
        cancel_tuning,
        paths,
        cfg.qbit_port,
    );
    let _ = tx.send(SupervisorCmd::Shutdown);
    let _ = sup_handle.join();
}
