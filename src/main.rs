#![forbid(unsafe_code)]
//! SigmaOS-display-hotplug — DRM hotplug CLI.
//!
//! Commands:
//!   hotplug list [--all]
//!   hotplug status <connector>
//!   hotplug watch [seconds]
//!   hotplug probe <connector>
//!
//! `list` reads /sys/class/drm connector state; `watch` streams parsed
//! `udevadm monitor -p -s drm` events for N seconds (default: forever).

use display_hotplug::{connector_info, drm_root, list_connectors, spawn_monitor, MonitorEvents};
use std::process::ExitCode;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-display-hotplug: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage: sigmaos-display-hotplug <command>\n\
         \n\
         commands:\n\
         \x20 list [--all]\n\
         \x20 status <connector>\n\
         \x20 watch [seconds]\n\
         \x20 probe <connector>";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }
    let Some((cmd, rest)) = args.split_first() else {
        usage();
    };
    let root = drm_root();
    match cmd.as_str() {
        "list" => {
            let all = rest.iter().any(|a| a == "--all" || a == "-a");
            match list_connectors(&root) {
                Ok(list) => {
                    for c in &list {
                        if !all && !c.is_connected() {
                            continue;
                        }
                        println!(
                            "{:<18} {:<13} {:<8} {} mode(s)",
                            c.name,
                            c.status,
                            c.enabled,
                            c.modes.len()
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => fail(format!("{}: {e}", root.display())),
            }
        }
        "status" => {
            let Some(name) = rest.first() else {
                return fail("usage: status <connector>");
            };
            match connector_info(&root, name) {
                Ok(Some(c)) => {
                    println!("connector:  {}", c.name);
                    println!("status:     {}", c.status);
                    println!("enabled:    {}", c.enabled);
                    println!("modes:      {}", c.modes.len());
                    for m in c.modes.iter().take(8) {
                        println!("  {m}");
                    }
                    if c.modes.len() > 8 {
                        println!("  ... ({} more)", c.modes.len() - 8);
                    }
                    ExitCode::SUCCESS
                }
                Ok(None) => fail(format!("connector {name:?} not found")),
                Err(e) => fail(format!("{}: {e}", root.display())),
            }
        }
        "probe" => {
            // Re-read status; useful after a suspected hotplug event.
            let Some(name) = rest.first() else {
                return fail("usage: probe <connector>");
            };
            match connector_info(&root, name) {
                Ok(Some(c)) => {
                    println!("{} {}", c.name, c.status);
                    ExitCode::SUCCESS
                }
                Ok(None) => fail(format!("connector {name:?} not found")),
                Err(e) => fail(format!("{}: {e}", root.display())),
            }
        }
        "watch" => {
            let secs = rest.first().and_then(|s| s.parse::<u64>().ok());
            let child = match spawn_monitor(secs) {
                Ok(c) => c,
                Err(e) => return fail(format!("cannot spawn udevadm monitor: {e}")),
            };
            let events = match MonitorEvents::new(child) {
                Ok(e) => e,
                Err(e) => return fail(e.to_string()),
            };
            let mut count = 0usize;
            for ev in events {
                match ev {
                    Ok(e) => {
                        if e.action.is_empty() {
                            continue;
                        }
                        count += 1;
                        match &e.connector {
                            Some(c) => println!("{} {} {}", e.timestamp, e.action, c),
                            None => println!("{} {} {}", e.timestamp, e.action, e.devpath),
                        }
                    }
                    Err(err) => return fail(err.to_string()),
                }
            }
            eprintln!("({} events)", count);
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}
