//! XDG Autostart: resolve `autostart/*.desktop` entries into commands.
//!
//! Only the facts a session needs to launch entries are evaluated: masking,
//! desktop filters, `TryExec`, and `X-GNOME-Autostart-enabled`. Delays, phases
//! and desktop-specific conditions are ignored.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use crate::{entry, executable_exists, read_bounded};

/// Directory entries examined per autostart directory.
const MAX_DIRECTORY_ENTRIES: usize = 1024;
/// Commands a session may launch from autostart.
pub const MAX_COMMANDS: usize = 64;

/// Inputs that decide which entries start. Injectable for tests.
#[derive(Clone, Debug, Default)]
pub struct AutostartEnvironment {
    /// Config directories, highest priority first.
    pub config_dirs: Vec<PathBuf>,
    pub path: Vec<PathBuf>,
    /// Desktop names matched against `OnlyShowIn` and `NotShowIn`.
    pub desktops: Vec<String>,
}

impl AutostartEnvironment {
    /// The process's XDG config directories, matched against `desktops`.
    pub fn from_process(desktops: &[&str]) -> Self {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let config_home = var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| var("HOME").map(|home| PathBuf::from(home).join(".config")));
        let system = var("XDG_CONFIG_DIRS").unwrap_or_else(|| "/etc/xdg".into());
        let mut config_dirs: Vec<PathBuf> = config_home.into_iter().collect();
        config_dirs.extend(
            system
                .split(':')
                .filter(|dir| !dir.is_empty())
                .map(PathBuf::from),
        );
        Self {
            config_dirs,
            path: std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect(),
            desktops: desktops.iter().map(|&name| name.to_owned()).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AutostartEntry {
    /// File name, for example `org.example.App.desktop`.
    pub id: String,
    pub argv: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Autostart {
    pub entries: Vec<AutostartEntry>,
    /// Entries meant to start that cannot: malformed `Exec` or `Terminal=true`.
    pub rejected: Vec<String>,
    /// True when a limit stopped the scan.
    pub truncated: bool,
}

/// Entries to start, in stable file-name order within each directory.
pub fn resolve(env: &AutostartEnvironment) -> Autostart {
    let mut result = Autostart::default();
    let mut seen = HashSet::new();
    let mut roots = HashSet::new();
    for dir in &env.config_dirs {
        let root = dir.join("autostart");
        if !roots.insert(root.clone()) {
            continue;
        }
        let Ok(read) = fs::read_dir(&root) else {
            continue;
        };
        let mut names = Vec::new();
        for item in read.filter_map(Result::ok) {
            if names.len() >= MAX_DIRECTORY_ENTRIES {
                result.truncated = true;
                break;
            }
            names.push(item.file_name());
        }
        names.sort();
        for name in names {
            let id = name.to_string_lossy().into_owned();
            // A higher-priority file of the same name replaces or masks this one.
            if !id.ends_with(".desktop") || !seen.insert(id.clone()) {
                continue;
            }
            let Some(text) = read_bounded(&root.join(&name)) else {
                continue;
            };
            match command(&id, &text, env) {
                Some(Ok(argv)) if result.entries.len() < MAX_COMMANDS => {
                    result.entries.push(AutostartEntry { id, argv });
                }
                Some(Ok(_)) => result.truncated = true,
                Some(Err(())) => result.rejected.push(id),
                None => {}
            }
        }
    }
    result
}

/// `None` when the entry is not meant to start here, `Err` when it cannot.
fn command(id: &str, text: &str, env: &AutostartEnvironment) -> Option<Result<Vec<String>, ()>> {
    let entry = entry::parse(text, &[]);
    let listed = |names: &[String]| names.iter().any(|n| env.desktops.contains(n));
    if !entry.is_application
        || entry.deleted
        || entry.autostart_disabled
        || (!entry.only_show_in.is_empty() && !listed(&entry.only_show_in))
        || listed(&entry.not_show_in)
        || entry
            .try_exec
            .as_deref()
            .is_some_and(|program| !executable_exists(program, &env.path))
    {
        return None;
    }
    if entry.terminal {
        return Some(Err(()));
    }
    let name = if entry.name.is_empty() {
        Path::new(id)
            .file_stem()
            .map_or(id.into(), |s| s.to_string_lossy())
    } else {
        entry.name.as_str().into()
    };
    Some(entry::argv(&entry.exec, &name).ok_or(()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, body: &str) {
        fs::create_dir_all(dir.join("autostart")).unwrap();
        fs::write(
            dir.join("autostart").join(name),
            format!("[Desktop Entry]\nType=Application\nName=Test\n{body}"),
        )
        .unwrap();
    }

    fn env(dirs: &[&Path]) -> AutostartEnvironment {
        AutostartEnvironment {
            config_dirs: dirs.iter().map(|d| d.to_path_buf()).collect(),
            path: vec![PathBuf::from("/bin"), PathBuf::from("/usr/bin")],
            desktops: vec!["Knave".into(), "Villain".into()],
        }
    }

    fn ids(autostart: &Autostart) -> Vec<&str> {
        autostart.entries.iter().map(|e| e.id.as_str()).collect()
    }

    #[test]
    fn user_entries_replace_and_mask_system_entries() {
        let user = tempfile::tempdir().unwrap();
        let system = tempfile::tempdir().unwrap();
        write(system.path(), "a.desktop", "Exec=system-a\n");
        write(system.path(), "b.desktop", "Exec=system-b\n");
        write(system.path(), "c.desktop", "Exec=system-c --flag %U\n");
        write(user.path(), "a.desktop", "Exec=user-a\n");
        write(user.path(), "b.desktop", "Exec=user-b\nHidden=true\n");
        let result = resolve(&env(&[user.path(), system.path()]));
        assert_eq!(
            result.entries,
            [
                AutostartEntry {
                    id: "a.desktop".into(),
                    argv: vec!["user-a".into()],
                },
                AutostartEntry {
                    id: "c.desktop".into(),
                    argv: vec!["system-c".into(), "--flag".into()],
                },
            ]
        );
        assert!(result.rejected.is_empty() && !result.truncated);
    }

    #[test]
    fn desktop_filters_try_exec_and_disabled_entries_are_honored() {
        let dir = tempfile::tempdir().unwrap();
        write(
            dir.path(),
            "knave.desktop",
            "Exec=x\nOnlyShowIn=Knave;\nNoDisplay=true\n",
        );
        write(dir.path(), "gnome.desktop", "Exec=x\nOnlyShowIn=GNOME;\n");
        write(dir.path(), "not.desktop", "Exec=x\nNotShowIn=Villain;\n");
        write(
            dir.path(),
            "missing.desktop",
            "Exec=x\nTryExec=knave-no-such-program\n",
        );
        write(dir.path(), "present.desktop", "Exec=x\nTryExec=sh\n");
        write(
            dir.path(),
            "off.desktop",
            "Exec=x\nX-GNOME-Autostart-enabled=false\n",
        );
        write(dir.path(), "link.desktop", "Exec=x\nType=Link\n");
        write(dir.path(), "notes.txt", "Exec=x\n");
        let result = resolve(&env(&[dir.path()]));
        assert_eq!(ids(&result), ["knave.desktop", "present.desktop"]);
    }

    #[test]
    fn unlaunchable_entries_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "term.desktop", "Exec=top\nTerminal=true\n");
        write(dir.path(), "quote.desktop", "Exec=app \"open\n");
        write(dir.path(), "empty.desktop", "Exec=\n");
        let result = resolve(&env(&[dir.path()]));
        assert!(result.entries.is_empty());
        assert_eq!(
            result.rejected,
            ["empty.desktop", "quote.desktop", "term.desktop"]
        );
    }

    #[test]
    fn command_count_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..MAX_COMMANDS + 2 {
            write(dir.path(), &format!("{index:03}.desktop"), "Exec=x\n");
        }
        let result = resolve(&env(&[dir.path(), dir.path()]));
        assert_eq!(result.entries.len(), MAX_COMMANDS);
        assert!(result.truncated);
    }
}
