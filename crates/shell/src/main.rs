#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod acts;
mod antigravity;
mod app;
mod clips;
mod context;
mod drop;
mod editor;
mod guard;
mod icons;
mod input;
mod install;
mod jobs;
mod layout;
mod overlay;
mod pick;
mod render;
mod search;
mod state;
mod style;
mod surface;
mod take;
mod ui;
mod uia;
mod update;
mod views;
mod win;

use smooth_platform::{taskbar, util};
use std::time::{Duration, Instant};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::UI::HiDpi::*;

const HELP: &str = "smooth [option]
  (nothing)     start, or open the settings of the running copy
  --try         start beside the Windows taskbar: nothing is hidden, no keys are taken
  --log         write a rolling diagnostic log (up to 1 MB) to smooth.log
  --quit        end the running copy
  --restore     bring the Windows taskbar back
  --version";

/// How long to wait for Explorer where there is nothing else to do.
const PATIENCE: Duration = Duration::from_secs(2);

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map_or("", |s| s.as_str());
    let first = arg(0);
    if matches!(first, "--render" | "--help" | "-h" | "/?" | "--version") {
        // A program without a console can still write to the one it was started from.
        let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
    }
    let end = |r: windows::core::Result<()>| {
        if let Err(e) = r {
            install::failed(&e);
            std::process::exit(1);
        }
    };
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    if first == taskbar::PLACE {
        return taskbar::place(&args[1..]);
    }
    smooth_core::i18n::set_language(util::system_look().language);
    let launch_flags = !args.is_empty() && args.iter().all(|a| matches!(a.as_str(), "--try" | "--log" | install::STARTUP));
    if args.is_empty() || launch_flags {
        let trial = args.iter().any(|a| a == "--try");
        let startup = args.iter().any(|a| a == install::STARTUP);
        let log = args.iter().any(|a| a == "--log") || std::env::var("SMOOTH_LOG").is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"));
        return run(trial, startup, log);
    }
    match first {
        "--render" => {
            if let Err(e) = render::run(&args[1..]) {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }
        "--guard" => guard::detach(arg(1).parse().unwrap_or(0)),
        "--watch" => guard::watch(arg(1).parse().unwrap_or(0)),
        "--handover" if !cfg!(feature = "msi") => update::hand_over(arg(1).parse().unwrap_or(0), arg(2), &args[3.min(args.len())..]),
        "--restore" => taskbar::restore(),
        "--quit" if cfg!(feature = "msi") && !arg(1).is_empty() => {
            if install::stop(std::path::Path::new(arg(1))).is_err() {
                std::process::exit(1);
            }
        }
        "--quit" => {
            // Come back only when it is gone, so that whatever follows can start a new one.
            if let Some(pid) = win::call(win::Call::Quit) {
                guard::ended(pid, Duration::from_secs(10));
            }
        }
        "--install" | "--uninstall" if cfg!(feature = "msi") => {
            util::open("ms-settings:appsfeatures");
        }
        "--install" => end(install::install()),
        "--uninstall" => end(install::uninstall()),
        "--claude-statusline" => install::claude_line(),
        "--version" => println!("{} {}", smooth_core::APP, env!("CARGO_PKG_VERSION")),
        "--help" | "-h" | "/?" => {
            println!("{HELP}");
            if !cfg!(feature = "msi") {
                println!("  --install     copy to your programs, with a shortcut\n  --uninstall   remove that copy");
            }
        }
        other => {
            eprintln!("unknown option: {other}\n{HELP}");
            std::process::exit(2);
        }
    }
}

fn run(trial: bool, startup: bool, log: bool) {
    let since = Instant::now();
    while !guard::alone() {
        if startup {
            return;
        }
        let current = std::env::current_exe().ok().map(|p| p.to_string_lossy().into_owned());
        let other_exe = win::owner_pid().and_then(util::process_path).zip(current).is_some_and(|(running, mine)| !running.eq_ignore_ascii_case(&mine));
        if other_exe {
            if let Some(pid) = win::call(win::Call::Quit) {
                let _ = guard::ended(pid, Duration::from_secs(5));
                continue;
            }
        }
        match win::call(win::Call::Show) {
            Some(pid) if !guard::ended(pid, Duration::from_millis(1500)) => return,
            _ if since.elapsed() > Duration::from_secs(5) => return,
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    let var = |k: &str| std::env::var(k).ok();
    let screens = var("SMOOTH_SCREEN").map_or(0, |s| s.split(',').filter_map(|n| n.trim().parse::<u32>().ok()).filter(|n| *n < 32).fold(0, |bits, n| bits | 1 << n));
    let log_path = util::data_dir().join("smooth.log");
    if log {
        smooth_platform::diag::enable(log_path.clone());
        smooth_platform::diag_log!("start", "trial={} startup={} screens={:#x}", trial, startup, screens);
    }
    let how = app::Run { trial, hands_off: var("SMOOTH_TEST").is_some(), screens };
    if startup {
        // Sign-in can run the shortcut before Explorer has created the first taskbar.
        while since.elapsed() < Duration::from_secs(12) && (taskbar::explorer_bars().is_empty() || util::monitors().is_empty()) {
            std::thread::sleep(Duration::from_millis(250));
        }
    }
    if !trial {
        // A copy that did not end properly may have left the taskbar hidden.
        taskbar::give_back(PATIENCE);
        guard::start();
    }
    let before = std::panic::take_hook();
    let panic_log = log_path.clone();
    std::panic::set_hook(Box::new(move |p| {
        let text = format!("{} {}\n{p}\n{}\n", smooth_core::APP, env!("CARGO_PKG_VERSION"), std::backtrace::Backtrace::force_capture());
        let _ = std::fs::write(util::data_dir().join("crash.txt"), &text);
        smooth_platform::diag::log_panic(panic_log.clone(), &text);
        before(p);
    }));
    match std::panic::catch_unwind(|| app::start(how)) {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            smooth_platform::diag::log_panic(log_path, &format!("fatal: {e}\n"));
            if !trial {
                taskbar::give_back(PATIENCE);
            }
            install::failed(&e);
            std::process::exit(1);
        }
        Err(_) => {
            if !trial {
                taskbar::give_back(PATIENCE);
            }
            std::process::exit(guard::PANIC as i32);
        }
    }
}
