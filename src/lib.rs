#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-display-hotplug: DRM connector enumeration and udev hotplug
//! event parsing.
//!
//! Inspired by `udev(7)` monitor rules and Debian's display tooling:
//! reads connector state from `/sys/class/drm` and parses
//! `udevadm monitor -p -s drm` output into typed hotplug events.

use std::fs;
use std::io::{self, BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};

/// DRM sysfs root (`$SIGMAOS_DRM_ROOT` override for tests).
pub fn drm_root() -> PathBuf {
    std::env::var("SIGMAOS_DRM_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/sys/class/drm"))
}

/// udevadm binary path (`$SIGMAOS_UDEVADM` override for tests).
pub fn udevadm_bin() -> PathBuf {
    std::env::var("SIGMAOS_UDEVADM")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/usr/bin/udevadm"))
}

/// A DRM connector discovered under /sys/class/drm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connector {
    /// Sysfs directory name, e.g. `card1-eDP-1`.
    pub name: String,
    /// Connector status: `connected`, `disconnected`, `unknown`, or the
    /// raw file contents if unrecognized.
    pub status: String,
    /// `enabled` file contents (`enabled`, `disabled`, `dpms`).
    pub enabled: String,
    /// Modes advertised by the connector (first line of `modes`).
    pub modes: Vec<String>,
}

impl Connector {
    pub fn is_connected(&self) -> bool {
        self.status == "connected"
    }
}

fn read_trim(path: &Path) -> String {
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// List all connectors (`cardN-<type>-<id>` entries) in a drm root.
pub fn list_connectors(root: &Path) -> io::Result<Vec<Connector>> {
    let mut out = Vec::new();
    let rd = match fs::read_dir(root) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
            .to_string();
        // Connectors look like card1-eDP-1; skip cardN, renderD*, version.
        if !is_connector_name(&name) {
            continue;
        }
        let modes = fs::read_to_string(path.join("modes"))
            .map(|s| {
                s.lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        out.push(Connector {
            name,
            status: read_trim(&path.join("status")),
            enabled: read_trim(&path.join("enabled")),
            modes,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// `card1-eDP-1` style names contain a `-` after `cardN`.
fn is_connector_name(name: &str) -> bool {
    name.starts_with("card")
        && name[4..].chars().next().is_some_and(|c| c.is_ascii_digit())
        && name.contains('-')
}

/// Find one connector by name in a drm root.
pub fn connector_info(root: &Path, name: &str) -> io::Result<Option<Connector>> {
    Ok(list_connectors(root)?.into_iter().find(|c| c.name == name))
}

/// A parsed udev hotplug event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotplugEvent {
    /// udev action: `add`, `change`, `remove`, ...
    pub action: String,
    /// Device path under /devices, e.g. `.../drm/card1/card1-DP-1`.
    pub devpath: String,
    /// Kernel timestamp in microseconds (raw `[12345.678]` bracket).
    pub timestamp: String,
    /// DRM connector name if derivable from the devpath tail.
    pub connector: Option<String>,
}

/// Parse one `udevadm monitor` output line.
/// Format: `KERNEL[1234.567890] add /devices/.../card1-DP-1 (drm)`
/// Returns `None` for blank/comment/heartbeat lines.
pub fn parse_udev_line(line: &str) -> Option<HotplugEvent> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    // KERNEL[ts] ACTION DEVPATH (SUBSYS)
    let rest = line.strip_prefix("KERNEL")?;
    let close = rest.find(']')?;
    let timestamp = rest[1..close].to_string();
    let rest = rest[close + 1..].trim_start();
    let mut parts = rest.splitn(3, char::is_whitespace);
    let action = parts.next()?.to_string();
    let devpath = parts.next()?.to_string();
    // devpath tail after last '/' is the connector name when it matches
    // cardN-...; udev may also emit the parent card dir.
    let connector = devpath
        .rsplit('/')
        .next()
        .filter(|n| is_connector_name(n))
        .map(str::to_string);
    Some(HotplugEvent {
        action,
        devpath,
        timestamp,
        connector,
    })
}

/// Spawn `udevadm monitor -p -s drm` (or env binary) and return the child.
/// When `timeout_secs` is `Some`, the monitor is wrapped in `timeout` so
/// it exits on its own — readers then see EOF instead of blocking.
pub fn spawn_monitor(timeout_secs: Option<u64>) -> io::Result<Child> {
    let bin = udevadm_bin();
    let mut cmd = if let Some(s) = timeout_secs {
        let mut c = Command::new("timeout");
        c.arg(s.to_string());
        c.arg(&bin);
        c
    } else {
        Command::new(&bin)
    };
    cmd.args(["monitor", "-p", "-s", "drm"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

/// Iterator over hotplug events from a running monitor child.
pub struct MonitorEvents {
    reader: BufReader<ChildStdout>,
}

impl MonitorEvents {
    /// Wrap a spawned monitor child.
    pub fn new(mut child: Child) -> io::Result<Self> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("no stdout"))?;
        Ok(Self {
            reader: BufReader::new(stdout),
        })
    }
}

impl Iterator for MonitorEvents {
    type Item = io::Result<HotplugEvent>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut line = String::new();
        match self.reader.read_line(&mut line) {
            Ok(0) => None,
            Ok(_) => Some(Ok(parse_udev_line(&line).unwrap_or(HotplugEvent {
                action: String::new(),
                devpath: String::new(),
                timestamp: String::new(),
                connector: None,
            }))),
            Err(e) => Some(Err(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_udev_lines() {
        let ev = parse_udev_line(
            "KERNEL[12345.678901] add /devices/pci0000:00/.../drm/card1/card1-DP-1 (drm)",
        )
        .unwrap();
        assert_eq!(ev.action, "add");
        assert_eq!(ev.timestamp, "12345.678901");
        assert_eq!(ev.connector.as_deref(), Some("card1-DP-1"));
        let ev2 = parse_udev_line("KERNEL[1.0] remove /devices/.../drm/card1/card1-HDMI-A-1 (drm)")
            .unwrap();
        assert_eq!(ev2.action, "remove");
        assert_eq!(ev2.connector.as_deref(), Some("card1-HDMI-A-1"));
        // Non-connector paths still parse, connector is None.
        let ev3 = parse_udev_line("KERNEL[2.0] change /devices/.../drm/card1 (drm)").unwrap();
        assert_eq!(ev3.connector, None);
        assert!(parse_udev_line("# heartbeat").is_none());
        assert!(parse_udev_line("").is_none());
        assert!(parse_udev_line("garbage").is_none());
    }

    #[test]
    fn list_fixture_connectors() {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sdrm-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let conn = dir.join("card1-eDP-1");
        fs::create_dir_all(&conn).unwrap();
        fs::create_dir_all(dir.join("card1")).unwrap(); // not a connector
        fs::write(conn.join("status"), "connected\n").unwrap();
        fs::write(conn.join("enabled"), "enabled\n").unwrap();
        fs::write(conn.join("modes"), "1920x1080\n1280x720\n").unwrap();
        let list = list_connectors(&dir).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].is_connected());
        assert_eq!(list[0].modes.len(), 2);
        assert!(connector_info(&dir, "card1-eDP-1").unwrap().is_some());
        assert!(connector_info(&dir, "nope").unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
