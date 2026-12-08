//! Application discovery from freedesktop `.desktop` entries, command parsing, and detached spawning.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use crate::config::KnownAppRecord;
use crate::model::AppKey;

const TRAY_KEYWORDS: &[&str] = &[
    "tray",
    "applet",
    "indicator",
    "systray",
    "clipboard",
    "copyq",
    "blueman",
    "nm-applet",
    "ktts",
    "desk-buddy",
    "discord",
    "telegram",
    "flameshot",
];

/// Source category for a parsed `.desktop` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryOrigin {
    Autostart,
    Application,
}

/// Discovered desktop or previously seen application candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedApp {
    pub key: AppKey,
    pub name: String,
    pub argv: Vec<String>,
    pub icon: Option<String>,
    pub likely_tray: bool,
}

fn strip_exec_field_codes(token: &str) -> Option<String> {
    let mut out = String::with_capacity(token.len());
    let mut chars = token.chars();
    let mut stripped_any = false;
    while let Some(ch) = chars.next() {
        if ch == '%' {
            match chars.next() {
                Some('%') | None => out.push('%'),
                Some(
                    'u' | 'U' | 'f' | 'F' | 'i' | 'c' | 'k' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm',
                ) => {
                    stripped_any = true;
                }
                Some(other) => {
                    out.push('%');
                    out.push(other);
                }
            }
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() && stripped_any {
        None
    } else {
        Some(out)
    }
}

fn matches_tray_keyword(haystack: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    TRAY_KEYWORDS.iter().any(|kw| lower.contains(kw))
}

fn non_empty_icon(icon: Option<&str>) -> Option<String> {
    icon.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn sort_detected(apps: &mut [DetectedApp]) {
    apps.sort_by(|a, b| {
        b.likely_tray
            .cmp(&a.likely_tray)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.key.cmp(&b.key))
    });
}

/// Parse the `[Desktop Entry]` section of a freedesktop `.desktop` file.
#[must_use]
pub fn parse_desktop_entry(content: &str, origin: EntryOrigin) -> Option<DetectedApp> {
    let mut in_desktop_entry = false;
    let mut entry_type: Option<&str> = None;
    let mut name: Option<&str> = None;
    let mut exec: Option<&str> = None;
    let mut icon: Option<&str> = None;
    let mut categories: Option<&str> = None;
    let mut keywords: Option<&str> = None;
    let mut hidden = false;
    let mut terminal = false;
    let mut no_display = false;

    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if line == "[Desktop Entry]" {
                in_desktop_entry = true;
                continue;
            }
            if in_desktop_entry {
                break;
            }
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "Type" => entry_type = Some(value),
            "Name" => name = Some(value),
            "Exec" => exec = Some(value),
            "Icon" => icon = Some(value),
            "Categories" => categories = Some(value),
            "Keywords" => keywords = Some(value),
            "Hidden" => hidden = value.eq_ignore_ascii_case("true"),
            "Terminal" => terminal = value.eq_ignore_ascii_case("true"),
            "NoDisplay" => no_display = value.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }

    if entry_type != Some("Application") || hidden || terminal {
        return None;
    }
    // Many autostart tray applets (e.g. nm-applet, blueman-applet) set NoDisplay=true.
    if no_display && origin == EntryOrigin::Application {
        return None;
    }

    let name = name.filter(|s| !s.is_empty())?;
    let exec = exec.filter(|s| !s.is_empty())?;
    let argv: Vec<String> = shlex::split(exec)?
        .into_iter()
        .filter_map(|tok| strip_exec_field_codes(&tok))
        .collect();
    let program = argv.first().filter(|s| !s.trim().is_empty())?;

    let key = Path::new(program)
        .file_name()
        .and_then(|f| f.to_str())
        .and_then(AppKey::try_new)
        .or_else(|| AppKey::try_new(name))?;

    let likely_tray = origin == EntryOrigin::Autostart
        || [categories, keywords, Some(name), Some(exec)]
            .into_iter()
            .flatten()
            .any(matches_tray_keyword);

    Some(DetectedApp {
        key,
        name: name.to_owned(),
        argv,
        icon: non_empty_icon(icon),
        likely_tray,
    })
}

/// Split a user-entered command line for direct execution without invoking a shell.
#[must_use]
pub fn parse_custom_command(raw: &str) -> Option<Vec<String>> {
    let argv = shlex::split(raw.trim())?;
    if argv.first().is_none_or(|arg| arg.trim().is_empty()) {
        return None;
    }
    Some(argv)
}

fn xdg_dir(env_var: &str, fallback_rel: &str) -> Option<PathBuf> {
    if let Some(val) = env::var_os(env_var) {
        let path = PathBuf::from(val);
        if path.is_absolute() {
            return Some(path);
        }
    }
    env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(|home| PathBuf::from(home).join(fallback_rel))
}

fn xdg_scan_dirs() -> Vec<(PathBuf, EntryOrigin)> {
    let mut dirs = Vec::new();
    if let Some(cfg_home) = xdg_dir("XDG_CONFIG_HOME", ".config") {
        dirs.push((cfg_home.join("autostart"), EntryOrigin::Autostart));
    }
    dirs.push((PathBuf::from("/etc/xdg/autostart"), EntryOrigin::Autostart));

    if let Some(data_home) = xdg_dir("XDG_DATA_HOME", ".local/share") {
        dirs.push((data_home.join("applications"), EntryOrigin::Application));
    }
    let data_dirs: Vec<PathBuf> = env::var_os("XDG_DATA_DIRS")
        .map(|raw| {
            env::split_paths(&raw)
                .filter(|p| p.is_absolute())
                .collect::<Vec<_>>()
        })
        .filter(|paths| !paths.is_empty())
        .unwrap_or_else(|| {
            vec![
                PathBuf::from("/usr/local/share"),
                PathBuf::from("/usr/share"),
            ]
        });
    for dir in data_dirs {
        dirs.push((dir.join("applications"), EntryOrigin::Application));
    }
    dirs
}

fn origin_rank(origin: EntryOrigin, likely_tray: bool) -> (bool, bool) {
    (origin == EntryOrigin::Autostart, likely_tray)
}

fn upsert_scanned(
    by_key: &mut BTreeMap<AppKey, (EntryOrigin, DetectedApp)>,
    origin: EntryOrigin,
    mut candidate: DetectedApp,
) {
    match by_key.get_mut(&candidate.key) {
        Some((existing_origin, existing_app)) => {
            if origin_rank(origin, candidate.likely_tray)
                > origin_rank(*existing_origin, existing_app.likely_tray)
            {
                if candidate.icon.is_none() {
                    candidate.icon = existing_app.icon.take();
                }
                *existing_origin = origin;
                *existing_app = candidate;
            } else if existing_app.icon.is_none() && candidate.icon.is_some() {
                existing_app.icon = candidate.icon;
            }
        }
        None => {
            by_key.insert(candidate.key.clone(), (origin, candidate));
        }
    }
}

fn scan_dirs(dirs: &[(PathBuf, EntryOrigin)]) -> Vec<DetectedApp> {
    let mut by_key: BTreeMap<AppKey, (EntryOrigin, DetectedApp)> = BTreeMap::new();

    for (dir, origin) in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "desktop"))
            .collect();
        paths.sort();

        for path in paths {
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(app) = parse_desktop_entry(&content, *origin) else {
                continue;
            };
            upsert_scanned(&mut by_key, *origin, app);
        }
    }

    let mut apps: Vec<DetectedApp> = by_key.into_values().map(|(_, app)| app).collect();
    sort_detected(&mut apps);
    apps
}

/// Scan XDG autostart and application directories for launchable `.desktop` entries.
#[must_use]
pub fn scan_xdg_apps() -> Vec<DetectedApp> {
    scan_dirs(&xdg_scan_dirs())
}

/// Convert persisted `KnownAppRecord` history into `DetectedApp` candidates.
#[must_use]
pub fn detected_from_known(known: &[KnownAppRecord]) -> Vec<DetectedApp> {
    known
        .iter()
        .filter(|rec| rec.argv.first().is_some_and(|arg| !arg.trim().is_empty()))
        .map(|rec| {
            let name = if rec.name.trim().is_empty() {
                rec.id.as_str().to_owned()
            } else {
                rec.name.clone()
            };
            DetectedApp {
                key: rec.id.clone(),
                name,
                argv: rec.argv.clone(),
                icon: non_empty_icon(rec.icon.as_deref()),
                likely_tray: true,
            }
        })
        .collect()
}

/// Merge previously seen apps with XDG scan results, excluding already managed `AppKey`s.
#[must_use]
pub fn merge_detected(
    seen: &[DetectedApp],
    scanned: &[DetectedApp],
    managed_keys: &[AppKey],
) -> Vec<DetectedApp> {
    let managed: HashSet<&AppKey> = managed_keys.iter().collect();
    let mut merged: BTreeMap<AppKey, (bool, DetectedApp)> = BTreeMap::new();

    for app in seen {
        if managed.contains(&app.key) {
            continue;
        }
        let icon = non_empty_icon(app.icon.as_deref());
        match merged.get_mut(&app.key) {
            Some((_, existing)) => {
                if existing.icon.is_none() {
                    existing.icon = icon;
                }
            }
            None => {
                merged.insert(
                    app.key.clone(),
                    (
                        true,
                        DetectedApp {
                            key: app.key.clone(),
                            name: app.name.clone(),
                            argv: app.argv.clone(),
                            icon,
                            likely_tray: true,
                        },
                    ),
                );
            }
        }
    }

    for app in scanned {
        if managed.contains(&app.key) {
            continue;
        }
        let icon = non_empty_icon(app.icon.as_deref());
        match merged.get_mut(&app.key) {
            Some((from_seen, existing)) => {
                if *from_seen {
                    if existing.icon.is_none() {
                        existing.icon = icon;
                    }
                } else if app.likely_tray && !existing.likely_tray {
                    let fallback_icon = icon.or_else(|| existing.icon.take());
                    *existing = DetectedApp {
                        key: app.key.clone(),
                        name: app.name.clone(),
                        argv: app.argv.clone(),
                        icon: fallback_icon,
                        likely_tray: true,
                    };
                } else if existing.icon.is_none() {
                    existing.icon = icon;
                }
            }
            None => {
                merged.insert(
                    app.key.clone(),
                    (
                        false,
                        DetectedApp {
                            key: app.key.clone(),
                            name: app.name.clone(),
                            argv: app.argv.clone(),
                            icon,
                            likely_tray: app.likely_tray,
                        },
                    ),
                );
            }
        }
    }

    let mut result: Vec<DetectedApp> = merged.into_values().map(|(_, app)| app).collect();
    sort_detected(&mut result);
    result
}

/// Spawn a detached child process in its own session with null stdio.
///
/// # Errors
/// Returns an error if `argv` is empty, `argv[0]` is empty, or spawning the process fails.
pub fn spawn_detached(argv: &[String]) -> Result<u32> {
    let Some((program, rest)) = argv.split_first() else {
        bail!("cannot spawn detached process: empty command");
    };
    if program.trim().is_empty() {
        bail!("cannot spawn detached process: empty executable");
    }

    let mut cmd = Command::new(program);
    cmd.args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    // SAFETY: libc::setsid is async-signal-safe and has no memory preconditions.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let child = cmd
        .spawn()
        .with_context(|| format!("failed to spawn detached command {program:?}"))?;
    Ok(child.id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_desktop_exec_and_strips_field_codes() {
        let content = "\
# Comment before header
[Desktop Entry]
Type=Application
Name=CopyQ
Exec=/usr/bin/copyq --session \"work space\" --fmt 100%% --lit %%u %U %f %F %i %c %k %d %D %n %N %v %m
Icon=  copyq  
Categories=Utility;Clipboard;

[Desktop Action new-tab]
Name=Ignored Action
Exec=/usr/bin/wrong-binary
";

        let app = parse_desktop_entry(content, EntryOrigin::Application)
            .expect("valid desktop entry should parse");
        assert_eq!(app.key, AppKey::try_new("copyq").unwrap());
        assert_eq!(app.name, "CopyQ");
        assert_eq!(
            app.argv,
            vec![
                "/usr/bin/copyq",
                "--session",
                "work space",
                "--fmt",
                "100%",
                "--lit",
                "%u",
            ]
        );
        assert_eq!(app.icon.as_deref(), Some("copyq"));
        assert!(app.likely_tray);

        let terminal_entry = "\
[Desktop Entry]
Type=Application
Name=Htop
Exec=htop
Terminal=true
";
        assert!(parse_desktop_entry(terminal_entry, EntryOrigin::Application).is_none());

        let link_entry = "\
[Desktop Entry]
Type=Link
Name=Docs
Exec=xdg-open https://example.com
";
        assert!(parse_desktop_entry(link_entry, EntryOrigin::Application).is_none());
    }

    #[test]
    fn custom_command_splits_safely_without_shell() {
        assert_eq!(
            parse_custom_command("  /usr/bin/ktts --voice 'en us' --rate \"1.2\"  "),
            Some(vec![
                "/usr/bin/ktts".to_owned(),
                "--voice".to_owned(),
                "en us".to_owned(),
                "--rate".to_owned(),
                "1.2".to_owned(),
            ])
        );
        assert_eq!(
            parse_custom_command("my-app --arg foo;bar"),
            Some(vec![
                "my-app".to_owned(),
                "--arg".to_owned(),
                "foo;bar".to_owned(),
            ])
        );
        assert_eq!(parse_custom_command(""), None);
        assert_eq!(parse_custom_command("   "), None);
        assert_eq!(parse_custom_command("\"\""), None);
        assert_eq!(parse_custom_command("copyq \"unclosed quote"), None);
    }

    #[test]
    fn merge_excludes_already_managed_keys_and_prefers_seen_history() {
        let copyq = AppKey::try_new("copyq").unwrap();
        let ktts = AppKey::try_new("ktts").unwrap();
        let firefox = AppKey::try_new("firefox").unwrap();
        let alpha = AppKey::try_new("alpha").unwrap();

        let known = vec![
            KnownAppRecord {
                id: ktts.clone(),
                name: "Kokoro TTS".to_owned(),
                argv: vec!["ktts".to_owned(), "--tray".to_owned()],
                icon: None,
                last_seen_unix: 100,
            },
            KnownAppRecord {
                id: copyq.clone(),
                name: "CopyQ".to_owned(),
                argv: vec!["copyq".to_owned()],
                icon: Some("copyq".to_owned()),
                last_seen_unix: 200,
            },
            KnownAppRecord {
                id: AppKey::try_new("empty").unwrap(),
                name: "Empty".to_owned(),
                argv: vec![],
                icon: None,
                last_seen_unix: 300,
            },
        ];
        let seen = detected_from_known(&known);
        assert_eq!(seen.len(), 2);
        assert!(seen.iter().all(|a| a.likely_tray));

        let scanned = vec![
            DetectedApp {
                key: ktts.clone(),
                name: "KTTS Desktop".to_owned(),
                argv: vec!["/usr/bin/ktts".to_owned()],
                icon: Some("audio-x-generic".to_owned()),
                likely_tray: false,
            },
            DetectedApp {
                key: firefox.clone(),
                name: "Firefox".to_owned(),
                argv: vec!["firefox".to_owned()],
                icon: Some("firefox".to_owned()),
                likely_tray: false,
            },
            DetectedApp {
                key: alpha.clone(),
                name: "alpha applet".to_owned(),
                argv: vec!["alpha-applet".to_owned()],
                icon: None,
                likely_tray: true,
            },
        ];

        let merged = merge_detected(&seen, &scanned, std::slice::from_ref(&copyq));
        let keys: Vec<&str> = merged.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, vec!["alpha", "ktts", "firefox"]);

        let merged_ktts = &merged[1];
        assert_eq!(merged_ktts.name, "Kokoro TTS");
        assert_eq!(merged_ktts.argv, vec!["ktts", "--tray"]);
        assert_eq!(merged_ktts.icon.as_deref(), Some("audio-x-generic"));
        assert!(merged_ktts.likely_tray);
    }

    #[test]
    fn autostart_nodisplay_tray_applet_is_detected_while_hidden_is_skipped() {
        let nodisplay_applet = "\
[Desktop Entry]
Type=Application
Name=NetworkManager Applet
Exec=nm-applet
Icon=nm-device-wireless
NoDisplay=true
";
        let autostart = parse_desktop_entry(nodisplay_applet, EntryOrigin::Autostart)
            .expect("autostart NoDisplay applet should be detected");
        assert_eq!(autostart.key, AppKey::try_new("nm-applet").unwrap());
        assert!(autostart.likely_tray);
        assert_eq!(autostart.icon.as_deref(), Some("nm-device-wireless"));

        assert!(parse_desktop_entry(nodisplay_applet, EntryOrigin::Application).is_none());

        let hidden_applet = "\
[Desktop Entry]
Type=Application
Name=Disabled Applet
Exec=blueman-applet
Hidden=true
";
        assert!(parse_desktop_entry(hidden_applet, EntryOrigin::Autostart).is_none());
        assert!(parse_desktop_entry(hidden_applet, EntryOrigin::Application).is_none());
    }

    #[test]
    fn scan_dirs_prefers_autostart_and_backfills_icon() {
        let dir = tempfile::tempdir().expect("tempdir");
        let autostart_dir = dir.path().join("autostart");
        let apps_dir = dir.path().join("applications");
        fs::create_dir_all(&autostart_dir).expect("create autostart dir");
        fs::create_dir_all(&apps_dir).expect("create apps dir");

        fs::write(
            autostart_dir.join("blueman.desktop"),
            "[Desktop Entry]\nType=Application\nName=Blueman Autostart\nExec=blueman-applet --autostart\nNoDisplay=true\n",
        )
        .expect("write autostart desktop");
        fs::write(
            apps_dir.join("blueman.desktop"),
            "[Desktop Entry]\nType=Application\nName=Blueman App\nExec=blueman-applet\nIcon=blueman\n",
        )
        .expect("write app desktop");
        fs::write(apps_dir.join("README.txt"), "not a desktop file").expect("write txt");

        let scanned = scan_dirs(&[
            (apps_dir, EntryOrigin::Application),
            (autostart_dir, EntryOrigin::Autostart),
        ]);
        assert_eq!(scanned.len(), 1);
        assert_eq!(scanned[0].key, AppKey::try_new("blueman-applet").unwrap());
        assert_eq!(scanned[0].name, "Blueman Autostart");
        assert_eq!(scanned[0].argv, vec!["blueman-applet", "--autostart"]);
        assert_eq!(scanned[0].icon.as_deref(), Some("blueman"));
        assert!(scanned[0].likely_tray);
    }

    #[test]
    fn spawn_detached_rejects_empty_argv_and_spawns_true() {
        assert!(spawn_detached(&[]).is_err());
        assert!(spawn_detached(&[String::new()]).is_err());
        assert!(spawn_detached(&["   ".to_owned()]).is_err());

        let pid = spawn_detached(&["true".to_owned()]).expect("spawning `true` should succeed");
        assert!(pid > 0);
    }
}
