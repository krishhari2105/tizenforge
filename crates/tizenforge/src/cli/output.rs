//! Present a result to a person without changing the value sent to a script.
use crate::app::RunResult;
use crate::error::Result;
use crate::setup::{SAMSUNG_HOME, manifest, ui};
use serde::Serialize;
use serde_json::Value;
use std::io::{self, IsTerminal, Write};

#[derive(clap::Args, Debug)]
pub struct Output {
    /// Print JSON even in a terminal
    #[arg(long)]
    json: bool,
}

impl Output {
    pub fn human(&self) -> bool {
        !self.json && io::stdout().is_terminal()
    }

    pub fn print<T: Serialize>(&self, value: &T, summary: impl FnOnce() -> String) -> Result<()> {
        if self.human() {
            writeln!(io::stdout(), "{}", summary())?;
            Ok(())
        } else {
            super::print_json(value)
        }
    }
}

// TV names, APK labels and version strings can contain terminal control characters.
pub fn line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect::<String>().trim().to_owned()
}

pub fn installed(label: &str, version: &str) -> String {
    let name = format!("{} {}", line(label), line(version));
    format!("{} Installed {}", ui::success(), name.trim())
}

pub fn android(package: &str, label: &str, version: &str, runtime: bool) -> String {
    let label = if line(label).is_empty() { package } else { label };
    let mut text = installed(label, version);
    if runtime {
        text.push_str("\n  Installed the shared Android runtime.");
    }
    text.push_str(&format!("\n  To remove this app: tizenforge uninstall {}", line(package)));
    text
}

pub fn wrapped(package: &str, label: &str, version: &str, path: &std::path::Path) -> String {
    let label = if line(label).is_empty() { package } else { label };
    let name = format!("{} {}", line(label), line(version));
    format!("{} Wrapped {}\n  Saved: {}", ui::success(), name.trim(), path.display())
}

pub fn name(id: &str) -> String {
    if id == SAMSUNG_HOME {
        return "Samsung Home".into();
    }
    if id == crate::bootstrap::STARTUP_APP {
        return "Startup".into();
    }
    manifest::manifest().packages.iter().find(|p| p.id == id).map_or_else(|| line(id), |p| p.title.clone())
}

/// What the Home button opens, or `None` when the TV does not tell it.
pub fn home_label(state: &Value) -> Option<String> {
    let home = state["home"].as_str().filter(|home| !home.is_empty())?;
    Some(match (home.ends_with(".startup"), state["chosen"].as_str().filter(|id| !id.is_empty())) {
        (true, Some(id)) => format!("{} (via Startup)", name(id)),
        (true, None) => "Startup".into(),
        _ => name(home),
    })
}

/// What the TV opens at its start. Without the automatic start of Home, the TV opens live TV.
pub fn boot_label(state: &Value) -> Option<String> {
    match state["autostart"].as_i64()? {
        0 => Some("Live TV".into()),
        _ => state["home_appid"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(|id| if id.ends_with(".startup") { "Startup".into() } else { name(id) }),
    }
}

pub fn home(state: &Value, set: bool) -> String {
    let unknown = || "unknown".to_string();
    let mut text = if set { format!("{} Home changed\n", ui::success()) } else { String::new() };
    let indent = if set { "  " } else { "" };
    text.push_str(&format!("{indent}Home button  {}\n", home_label(state).unwrap_or_else(unknown)));
    text.push_str(&format!("{indent}TV start     {}", boot_label(state).unwrap_or_else(unknown)));
    text
}

pub fn run(result: &RunResult, passed: bool, out: &str) -> String {
    let app = line(&result.app);
    if !passed {
        let reason = match (&result.error, result.exit_code) {
            (Some(error), _) => line(error),
            (None, Some(code)) => format!("exit code {code}"),
            _ => "no successful exit was reported".into(),
        };
        return format!("{} {app} failed: {reason}\n  Check the logs in {}", ui::failure(), line(out));
    }
    let status = if !result.root {
        format!("Started {app}")
    } else if result.running == Some(true) {
        format!("{app} is running")
    } else if let Some(code) = result.exit_code {
        format!("{app} exited with code {code}")
    } else {
        format!("{app} finished")
    };
    let mut text = format!("{} {status}", ui::success());
    if let Some(note) = &result.note {
        text.push_str(&format!("\n  {}", line(note)));
    }
    if result.root {
        text.push_str(&format!("\n  Logs: {}", line(out)));
    }
    for path in &result.screenshots {
        text.push_str(&format!("\n  Screenshot: {}", line(path)));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_install_names_the_app_and_its_removal_without_control_characters() {
        assert!(installed("TizenForge Launcher", "0.1.0").ends_with(" Installed TizenForge Launcher 0.1.0"));
        let text = android("org.example.tv", "Example\u{1b}[31m", "2.0", true);
        assert!(text.contains("Example[31m") && text.contains("shared Android runtime"), "{text}");
        assert!(text.ends_with("tizenforge uninstall org.example.tv"), "{text}");
        assert!(android("org.example.tv", "", "", false).contains(" Installed org.example.tv\n"));
    }

    #[test]
    fn home_shows_the_button_and_the_start_of_the_tv() {
        let samsung = json!({"home": SAMSUNG_HOME, "home_appid": SAMSUNG_HOME, "autostart": 0});
        assert_eq!(home(&samsung, false), "Home button  Samsung Home\nTV start     Live TV");
        let startup = "io.github.tizenforge.system.startup";
        let launcher = "io.github.tizenforge.launcher";
        let chosen = json!({"home": startup, "chosen": launcher, "home_appid": startup, "autostart": 1});
        assert_eq!(home(&chosen, false), "Home button  TizenForge Launcher (via Startup)\nTV start     Startup");
        let boot = json!({"home": SAMSUNG_HOME, "home_appid": launcher, "autostart": 1});
        assert!(home(&boot, true).ends_with(" Home changed\n  Home button  Samsung Home\n  TV start     TizenForge Launcher"));
        assert_eq!(home(&json!({}), false), "Home button  unknown\nTV start     unknown");
    }

    #[test]
    fn a_pipe_and_the_flag_select_json() {
        assert!(!Output { json: true }.human());
    }
}
