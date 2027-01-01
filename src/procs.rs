//! The programs in memory, grouped by executable: what holds the RAM (and the VRAM, when the driver says) beside Basalt.
//! Only the programs of kind "app" can be closed from here, by their executable: never the system's, never a service,
//! never Basalt (which has its own Stop).

use serde::Serialize;
use std::collections::HashMap;
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    pub exe: Option<String>,
    /// basalt: this program and what it started; system: the operating system's own; service: outside any desktop
    /// session; app: the rest.
    pub kind: &'static str,
    pub count: usize,
    pub ram_bytes: u64,
    /// None when the driver gives no figure for these processes.
    pub vram_mib: Option<u64>,
}

/// One process, as read from the system.
pub struct Proc {
    pub pid: u32,
    pub parent: Option<u32>,
    pub name: String,
    pub exe: Option<String>,
    pub ram_bytes: u64,
    pub session: Option<u32>,
}

/// Whether an executable belongs to the operating system.
fn of_system(exe: &str) -> bool {
    let e = exe.to_lowercase().replace('/', "\\");
    if cfg!(windows) {
        e.contains("\\windows\\")
    } else {
        [
            "\\system\\",
            "\\usr\\libexec\\",
            "\\usr\\sbin\\",
            "\\sbin\\",
            "\\usr\\lib\\systemd\\",
        ]
        .iter()
        .any(|p| e.starts_with(p))
    }
}

/// The kind of each process, in the order given. own is the pid of this program: it and its descendants are Basalt's.
fn kinds(procs: &[Proc], own: u32) -> Vec<&'static str> {
    let parents: HashMap<u32, Option<u32>> = procs.iter().map(|p| (p.pid, p.parent)).collect();
    let ours = |pid: u32| {
        let (mut at, mut hops) = (Some(pid), 0);
        while let Some(p) = at {
            if p == own {
                return true;
            }
            hops += 1;
            if hops > 64 {
                break;
            }
            at = parents.get(&p).copied().flatten();
        }
        false
    };
    procs
        .iter()
        .map(|p| {
            if ours(p.pid) {
                "basalt"
            } else if p.exe.as_deref().is_none_or(of_system) {
                // No path to read: a protected process of the system.
                "system"
            } else if cfg!(windows) && p.session == Some(0) {
                "service"
            } else {
                "app"
            }
        })
        .collect()
}

/// The processes grouped by executable, the heaviest first.
pub fn group(procs: &[Proc], own: u32, vram: &HashMap<u32, u64>) -> Vec<Group> {
    let mut groups: HashMap<String, Group> = HashMap::new();
    for (p, kind) in procs.iter().zip(kinds(procs, own)) {
        let key = format!(
            "{kind}|{}",
            p.exe.as_deref().unwrap_or(&p.name).to_lowercase()
        );
        let g = groups.entry(key).or_insert_with(|| Group {
            name: p.name.clone(),
            exe: p.exe.clone(),
            kind,
            count: 0,
            ram_bytes: 0,
            vram_mib: None,
        });
        g.count += 1;
        g.ram_bytes += p.ram_bytes;
        if let Some(v) = vram.get(&p.pid) {
            g.vram_mib = Some(g.vram_mib.unwrap_or(0) + v);
        }
    }
    let mut out: Vec<Group> = groups.into_values().collect();
    out.sort_by(|a, b| {
        b.ram_bytes
            .cmp(&a.ram_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}

/// The VRAM each process holds, by pid, from "nvidia-smi --query-compute-apps=pid,used_memory --format=csv,noheader,nounits".
/// Lines without a figure ("[N/A]", as under Windows for many programs) are left out.
pub fn parse_vram(csv: &str) -> HashMap<u32, u64> {
    csv.lines()
        .filter_map(|l| {
            let (pid, mib) = l.split_once(',')?;
            Some((pid.trim().parse().ok()?, mib.trim().parse().ok()?))
        })
        .collect()
}

/// The processes a request to close this executable covers: those of kind "app" run from exactly that file. Empty for
/// anything of the system, of a service or of Basalt, whatever the request says.
pub fn closable(procs: &[Proc], own: u32, exe: &str) -> Vec<u32> {
    let want = exe.to_lowercase();
    procs
        .iter()
        .zip(kinds(procs, own))
        .filter(|(p, kind)| {
            *kind == "app" && p.exe.as_deref().is_some_and(|e| e.to_lowercase() == want)
        })
        .map(|(p, _)| p.pid)
        .collect()
}

/// What closing a program did.
#[derive(Serialize, Debug, Default)]
pub struct Closed {
    /// Processes found for the executable.
    pub found: usize,
    /// Still there a moment after being stopped (no right to stop them, as for a program run as administrator).
    pub left: usize,
    pub ram_bytes: u64,
}

/// Stops every process of an application, by force: the system gives no way to ask a window of another session to
/// close, so what the program had not saved is lost. The list is read again here: nothing is stopped on a pid given
/// from outside.
pub fn close(exe: &str, own: u32) -> Closed {
    let Some(s) = snapshot() else {
        return Closed::default();
    };
    let procs = list(&s);
    let pids = closable(&procs, own, exe);
    let ram_bytes = procs
        .iter()
        .filter(|p| pids.contains(&p.pid))
        .map(|p| p.ram_bytes)
        .sum();
    for pid in &pids {
        if let Some(p) = s.process(Pid::from_u32(*pid)) {
            p.kill();
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(700));
    let left = match snapshot() {
        Some(after) => {
            let now = list(&after);
            closable(&now, own, exe)
                .iter()
                .filter(|p| pids.contains(p))
                .count()
        }
        None => 0,
    };
    Closed {
        found: pids.len(),
        left,
        ram_bytes,
    }
}

/// Reads every process of the machine.
pub fn read() -> Vec<Proc> {
    snapshot().map(|s| list(&s)).unwrap_or_default()
}

fn snapshot() -> Option<System> {
    let mut s = System::new().ok()?;
    s.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_exe(UpdateKind::OnlyIfNotSet),
    );
    Some(s)
}

fn list(s: &System) -> Vec<Proc> {
    s.processes()
        .values()
        // Under Linux a thread is listed like a process: its memory is its process's.
        .filter(|p| p.thread_kind().is_none())
        .map(|p| Proc {
            pid: p.pid().as_u32(),
            parent: p.parent().map(Pid::as_u32),
            name: p.name().to_string_lossy().into_owned(),
            exe: p
                .exe()
                .map(|e| e.to_string_lossy().into_owned())
                .filter(|e| !e.is_empty()),
            ram_bytes: p.memory(),
            session: p.session_id().map(Pid::as_u32),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(
        pid: u32,
        parent: Option<u32>,
        name: &str,
        exe: Option<&str>,
        mib: u64,
        session: u32,
    ) -> Proc {
        Proc {
            pid,
            parent,
            name: name.into(),
            exe: exe.map(str::to_string),
            ram_bytes: mib << 20,
            session: Some(session),
        }
    }

    #[test]
    fn groups_by_executable_and_kind() {
        let procs = [
            p(
                10,
                None,
                "basalt-control",
                Some("/opt/bc/basalt-control"),
                30,
                0,
            ),
            p(
                11,
                Some(10),
                "basalt",
                Some("/opt/basalt/bin/basalt"),
                20000,
                0,
            ),
            p(
                12,
                Some(11),
                "python",
                Some("/opt/basalt/.venv/python"),
                100,
                0,
            ),
            p(20, None, "browser", Some("/apps/Browser/browser"), 400, 1),
            p(
                21,
                Some(20),
                "browser",
                Some("/apps/Browser/browser"),
                600,
                1,
            ),
            p(30, None, "kernel_task", None, 900, 0),
        ];
        let vram: HashMap<u32, u64> = [(11, 15000), (21, 300)].into();
        let g = group(&procs, 10, &vram);
        let names: Vec<(&str, &str, usize)> = g
            .iter()
            .map(|x| (x.name.as_str(), x.kind, x.count))
            .collect();
        assert_eq!(
            names,
            [
                ("basalt", "basalt", 1),
                ("browser", "app", 2),
                ("kernel_task", "system", 1),
                ("python", "basalt", 1),
                ("basalt-control", "basalt", 1)
            ]
        );
        assert_eq!(g[1].ram_bytes, 1000 << 20);
        assert_eq!(g[1].vram_mib, Some(300));
        assert_eq!(g[2].vram_mib, None);
        assert!(!read().is_empty());
        // Only an application is closed, and only by the exact file it runs from.
        assert_eq!(closable(&procs, 10, "/apps/browser/BROWSER"), [20, 21]);
        assert!(closable(&procs, 10, "/opt/basalt/bin/basalt").is_empty());
        assert!(closable(&procs, 10, "kernel_task").is_empty());
        assert!(closable(&procs, 10, "").is_empty());
    }

    #[test]
    fn reads_the_driver_s_list() {
        let v = parse_vram("1234, 15000\n77, [N/A]\n\nbad line\n9, 12\n");
        assert_eq!(v.len(), 2);
        assert_eq!(v[&1234], 15000);
        assert_eq!(v[&9], 12);
    }
}
