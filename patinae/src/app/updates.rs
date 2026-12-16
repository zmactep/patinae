//! Desktop release checks. Browser actions are always user-initiated.

use std::{
    fs,
    future::Future,
    path::PathBuf,
    pin::Pin,
    time::{Duration, SystemTime},
};

use patinae_cmd::tasks::{TaskData, TaskEffects, TaskId, TaskOutcome, TaskOutcomeStatus};
use patinae_framework::{
    kernel::AppKernel,
    tasks::{AsyncTask, TaskResult},
};
use slint::ComponentHandle;

use crate::{AppWindow, MenuState, NotificationState, UpdateNotice};

const LATEST: &str = "https://api.github.com/repos/zmactep/patinae/releases/latest";
const RELEASES: &str = concat!(env!("CARGO_PKG_REPOSITORY"), "/releases");
const CURRENT: &str = env!("CARGO_PKG_VERSION");
const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
pub(super) struct Updates {
    config_path: PathBuf,
    automatic: bool,
    pending: Option<Pending>,
}

struct Pending {
    id: TaskId,
    manual: bool,
}

impl Updates {
    pub(super) fn configure(&mut self, config_path: PathBuf, automatic: bool) {
        self.config_path = config_path;
        self.automatic = automatic;
    }

    pub(super) fn toggle(&mut self, window: &AppWindow) {
        let enabled = !self.automatic;
        match patinae_settings::config::save_auto_check_updates(&self.config_path, enabled) {
            Ok(()) => self.automatic = enabled,
            Err(error) => {
                log::warn!("{error}");
                show_message(
                    window,
                    "Could not save update preferences. Check config.toml.",
                );
            }
        }
        window
            .global::<MenuState>()
            .set_auto_check_updates(self.automatic);
    }

    pub(super) fn check_on_startup(&mut self, kernel: &AppKernel) {
        if self.automatic {
            self.start(kernel, false);
        }
    }

    pub(super) fn check_manually(&mut self, kernel: &AppKernel, window: &AppWindow) {
        window
            .global::<NotificationState>()
            .set_update(UpdateNotice::default());
        self.start(kernel, true);
        if self.pending.is_none() {
            show_message(
                window,
                "Could not start the update check. Please try again.",
            );
        }
    }

    fn start(&mut self, kernel: &AppKernel, manual: bool) {
        if let Some(check) = &mut self.pending {
            check.manual |= manual;
            return;
        }

        // Keep runtime state out of the user's TOML. Both checks count towards
        // the next automatic check, including attempts that fail offline.
        let stamp = self.config_path.with_file_name("last-update-check");
        if !manual
            && fs::metadata(&stamp)
                .and_then(|meta| meta.modified())
                .is_ok_and(|last| checked_recently(last, SystemTime::now()))
        {
            return;
        }
        match kernel.spawn_task(CheckLatest) {
            Ok(id) => {
                self.pending = Some(Pending { id, manual });
                if let Err(error) = fs::File::options()
                    .create(true)
                    .write(true)
                    .truncate(false)
                    .open(stamp)
                    .and_then(|file| file.set_modified(SystemTime::now()))
                {
                    log::warn!("Could not record update check: {error}");
                }
            }
            Err(error) => log::debug!("Cannot check for updates: {error}"),
        }
    }

    pub(super) fn is_background_check(&self, id: TaskId) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|check| check.id == id && !check.manual)
    }

    pub(super) fn poll(&mut self, kernel: &AppKernel, window: &AppWindow) {
        let Some(check) = &self.pending else { return };
        let manual = check.manual;
        let status = match kernel.tasks.get(check.id) {
            Ok(snapshot) => match snapshot.outcome {
                None => return,
                Some(outcome) => outcome.status,
            },
            Err(error) => TaskOutcome::failure("unavailable", error.to_string()).status,
        };
        self.pending = None;
        match status {
            TaskOutcomeStatus::Success { data: Some(data) } if manual || self.automatic => {
                window
                    .global::<NotificationState>()
                    .set_update(release_notice(data));
            }
            TaskOutcomeStatus::Success { data: None } if manual => {
                show_message(window, &format!("Patinae {CURRENT} is up to date."));
            }
            TaskOutcomeStatus::Failure { error } => {
                log::debug!("Update check failed: {error}");
                if manual {
                    show_message(
                        window,
                        "Could not check for updates on GitHub. Please try again.",
                    );
                }
            }
            _ => {}
        }
    }
}

fn checked_recently(last: SystemTime, now: SystemTime) -> bool {
    // A clock adjustment must not suppress all subsequent checks.
    now.duration_since(last)
        .is_ok_and(|elapsed| elapsed < INTERVAL)
}

fn show_message(window: &AppWindow, text: &str) {
    window
        .global::<NotificationState>()
        .set_update(UpdateNotice {
            text: text.into(),
            ..Default::default()
        });
}

struct CheckLatest;
struct CheckResult(TaskOutcome);

impl AsyncTask for CheckLatest {
    fn kind(&self) -> &str {
        "update_check"
    }

    fn notification_message(&self) -> String {
        "Checking for updates…".into()
    }

    fn execute(self: Box<Self>) -> Pin<Box<dyn Future<Output = Box<dyn TaskResult>> + Send>> {
        Box::pin(async {
            let outcome =
                match patinae_io::fetch::fetch_url_bytes(LATEST, Duration::from_secs(6)).await {
                    Ok(bytes) => match parse_release(
                        &bytes,
                        CURRENT,
                        std::env::consts::OS,
                        std::env::consts::ARCH,
                    ) {
                        Ok(data) => TaskOutcome::success(data, TaskEffects::None),
                        Err(message) => TaskOutcome::failure("invalid_release", message),
                    },
                    Err(error) => TaskOutcome::failure("network", error.to_string()),
                };
            Box::new(CheckResult(outcome)) as Box<dyn TaskResult>
        })
    }
}

impl TaskResult for CheckResult {
    fn apply(self: Box<Self>, _: &mut AppKernel, _: TaskId) -> TaskOutcome {
        self.0
    }
}

fn version(text: &str) -> Option<[u64; 3]> {
    let mut parts = text.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next()?;
        *number = part.parse().ok()?;
        if number.to_string() != part {
            return None;
        }
    }
    parts.next().is_none().then_some(numbers)
}

fn package(os: &str, arch: &str) -> Option<&'static str> {
    match (os, arch) {
        ("macos", "aarch64") => Some("Patinae.dmg"),
        ("windows", "x86_64") => Some("patinae-setup-windows-x86_64.exe"),
        ("windows", "aarch64") => Some("patinae-setup-windows-arm64.exe"),
        ("linux", "x86_64") => Some("patinae-linux-x86_64.tar.gz"),
        ("linux", "aarch64") => Some("patinae-linux-arm64.tar.gz"),
        _ => None,
    }
}

fn parse_release(
    bytes: &[u8],
    current: &str,
    os: &str,
    arch: &str,
) -> Result<Option<TaskData>, &'static str> {
    let release: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| "Invalid JSON")?;
    if release["draft"] != false || release["prerelease"] != false {
        return Err("Missing stable release");
    }
    let tag = release["tag_name"].as_str().ok_or("Missing release tag")?;
    let latest = tag
        .strip_prefix('v')
        .and_then(version)
        .ok_or("Invalid release tag")?;
    let assets = release["assets"]
        .as_array()
        .ok_or("Missing release assets")?;
    if latest <= version(current).ok_or("Invalid application version")? {
        return Ok(None);
    }

    // Only carry a canonical release tag and an exact, uploaded package name.
    // Never use a URL supplied by the release body or an asset.
    let package = package(os, arch).filter(|name| {
        assets
            .iter()
            .any(|asset| asset["name"] == *name && asset["state"] == "uploaded")
    });
    Ok(Some(TaskData {
        kind: "update_check".into(),
        schema_version: 1,
        payload: serde_json::json!({ "tag": tag, "package": package }),
    }))
}

fn release_notice(data: TaskData) -> UpdateNotice {
    let tag = data.payload["tag"].as_str().expect("validated release tag");
    let mut notice = UpdateNotice {
        text: format!("Patinae {tag} is available. You have {CURRENT}.").into(),
        notes_url: format!("{RELEASES}/tag/{tag}").into(),
        ..Default::default()
    };
    if let Some(name) = data.payload["package"].as_str() {
        notice.download_url = format!("{RELEASES}/download/{tag}/{name}").into();
        notice.download_label = if name.ends_with(".dmg") {
            "Download DMG"
        } else if name.ends_with(".exe") {
            "Download installer"
        } else {
            "Download tar.gz"
        }
        .into();
    }
    notice
}

#[test]
fn release_versions_require_a_newer_stable_tag() {
    let parse = |tag: &str| {
        let bytes = serde_json::to_vec(&serde_json::json!({
            "tag_name": tag, "draft": false, "prerelease": false, "assets": []
        }))
        .unwrap();
        parse_release(&bytes, "0.5.9", "macos", "aarch64")
    };
    assert!(parse("v0.5.9").unwrap().is_none());
    assert!(parse("v0.5.8").unwrap().is_none());
    let notice = release_notice(parse("v0.5.10").unwrap().unwrap());
    assert!(notice.download_url.is_empty());
    assert_eq!(
        notice.notes_url,
        "https://github.com/zmactep/patinae/releases/tag/v0.5.10"
    );
    for tag in ["v0.6.0-beta", "v0.6", "v0.6.0/other", "v0.6.01"] {
        assert!(parse(tag).is_err());
    }
}

#[test]
fn daily_check_handles_expiry_and_clock_changes() {
    let now = SystemTime::now();
    assert!(checked_recently(
        now - INTERVAL + Duration::from_secs(1),
        now
    ));
    assert!(!checked_recently(now - INTERVAL, now));
    assert!(!checked_recently(now + INTERVAL, now));
}

#[test]
fn auto_check_menu_tracks_the_saved_preference_even_when_saving_fails() {
    use super::{native_menu::events, App};
    use patinae_settings::config::initialize_config;

    i_slint_backend_testing::init_no_event_loop();
    let window = AppWindow::new().unwrap();
    let mut app = App::new();
    let path = super::temp_startup_path("updates.toml");
    let config = initialize_config(&path).unwrap();
    app.updates
        .configure(path.clone(), config.auto_check_updates);
    let toggle = |app: &mut App| {
        events::dispatch(
            events::Event::MenuAction("toggle-auto-check-updates".into()),
            app,
            &window,
        );
        window.global::<MenuState>().get_auto_check_updates()
    };
    assert!(!toggle(&mut app));
    assert!(!initialize_config(&path).unwrap().auto_check_updates);
    fs::write(&path, "[").unwrap();
    assert!(!toggle(&mut app));
    assert!(!window
        .global::<NotificationState>()
        .get_update()
        .text
        .is_empty());
    fs::remove_file(path).unwrap();
}

#[test]
fn release_packages_are_pinned_to_the_tag_and_platform() {
    let packages = [
        ("macos", "aarch64", "Patinae.dmg"),
        ("windows", "x86_64", "patinae-setup-windows-x86_64.exe"),
        ("windows", "aarch64", "patinae-setup-windows-arm64.exe"),
        ("linux", "x86_64", "patinae-linux-x86_64.tar.gz"),
        ("linux", "aarch64", "patinae-linux-arm64.tar.gz"),
    ];
    let mut release = serde_json::json!({
        "tag_name": "v1.0.0", "draft": false, "prerelease": false,
        "assets": packages.map(|(_, _, name)| serde_json::json!({
            "name": name, "state": "uploaded", "browser_download_url": "https://example.com/other"
        }))
    });
    let bytes = serde_json::to_vec(&release).unwrap();
    for (os, arch, name) in packages {
        let notice = release_notice(parse_release(&bytes, "0.9.9", os, arch).unwrap().unwrap());
        assert_eq!(
            notice.download_url.as_str(),
            format!("{RELEASES}/download/v1.0.0/{name}")
        );
    }
    let mac_notice = |data: &serde_json::Value, arch| {
        release_notice(
            parse_release(&serde_json::to_vec(data).unwrap(), "0.9.9", "macos", arch)
                .unwrap()
                .unwrap(),
        )
    };
    assert!(mac_notice(&release, "x86_64").download_url.is_empty());
    release["assets"][0]["state"] = "starter".into();
    assert!(mac_notice(&release, "aarch64").download_url.is_empty());
    for key in ["draft", "prerelease"] {
        release[key] = true.into();
        assert!(parse_release(
            &serde_json::to_vec(&release).unwrap(),
            "0.9.9",
            "macos",
            "aarch64"
        )
        .is_err());
        release[key] = false.into();
    }
    assert!(parse_release(b"{}", "0.9.9", "macos", "aarch64").is_err());
}
