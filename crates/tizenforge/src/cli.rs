pub(crate) mod output;

use crate::apk;
use crate::app;
use crate::error::{Error, Result};
use crate::home::{add_choice, choose, home_control};
use crate::install;
use crate::logs;
use crate::power;
use crate::session::{Host, Session, lock};
use crate::setup::check;
use crate::setup::manifest::{self, Package};
use crate::setup::source::Sources;
use crate::validate::validate_id;
use crate::vconf;
use clap::builder::styling::{AnsiColor, Styles};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use output::Output;
use serde::Serialize;
use serde_json::json;
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::OnceLock;

const STYLES: Styles = Styles::styled()
    .header(AnsiColor::Green.on_default().bold())
    .usage(AnsiColor::Green.on_default().bold())
    .literal(AnsiColor::Cyan.on_default().bold())
    .placeholder(AnsiColor::Cyan.on_default());

#[derive(Parser, Debug)]
#[command(name = "tizenforge", version, styles = STYLES)]
pub struct Args {
    /// TV address. Defaults to TV_HOST or the saved one
    #[arg(long, global = true, value_name = "ADDRESS", help_heading = "Global options")]
    pub host: Option<String>,
    #[command(subcommand)]
    pub command: Commands,
}

/// For the commands that work with and without root. The commands that always need root have no flag.
#[derive(clap::Args, Debug)]
pub struct Root {
    /// Allow full TV access through SSH (Root)
    #[arg(long)]
    pub root: bool,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Set up Launcher and services. Uses root by default.
    #[command(
        after_help = "Preview installation before making changes.\n\n  tizenforge setup --dry-run\n  tizenforge setup --with firewall --dry-run\n  tizenforge setup --no-root --dry-run\n\nOnly SSH, without the Launcher:\n\n  tizenforge install ssh"
    )]
    Setup {
        /// TV address to save for later commands
        address: Option<String>,
        /// Preview changes without applying them
        #[arg(long)]
        dry_run: bool,
        /// Do not use root. Leaves out the tools that need it
        #[arg(long)]
        no_root: bool,
        /// Tools: firewall,ssh-user,ssh-root,atl or none
        #[arg(long, value_delimiter = ',', value_name = "TOOLS")]
        with: Option<Vec<String>>,
        /// ask, continue, stop or rollback
        #[arg(long, value_enum, hide_possible_values = true, default_value = "ask", help_heading = "Automation", value_name = "ACTION")]
        on_failure: crate::setup::OnFailure,
        /// Skip confirmation. Use --with for optional tools
        #[arg(long, short = 'y', help_heading = "Automation")]
        yes: bool,
        /// Use a public key file for SSH
        #[arg(long = "ssh-key", value_name = "FILE", help_heading = "Automation")]
        ssh_keys: Vec<String>,
        /// Build pinned sources with Nix
        #[arg(long, help_heading = "Developer options")]
        from_source: bool,
        /// Use a specific flake for one package
        #[arg(long = "flake", value_name = "NAME=REF", help_heading = "Developer options")]
        flakes: Vec<String>,
        /// Use TPK files named by package ID
        #[arg(long, value_name = "FOLDER", help_heading = "Developer options")]
        packages: Option<String>,
    },
    /// Remove TizenForge from the TV and restore Samsung Home.
    #[command(
        after_help = "Without a setup record, teardown removes all TizenForge packages.\nWith a record, it keeps packages that existed before setup. Add --all\nto remove those too.\n\n  tizenforge teardown --dry-run\n  tizenforge teardown --apps\n  tizenforge teardown --all"
    )]
    Teardown {
        /// TV address. Defaults to the saved address
        address: Option<String>,
        /// Preview changes without applying them
        #[arg(long)]
        dry_run: bool,
        /// Also remove TizenForge packages that existed before setup
        #[arg(long)]
        all: bool,
        /// Also delete Android apps without a separate prompt
        #[arg(long)]
        apps: bool,
        /// Skip confirmation
        #[arg(long, short = 'y', help_heading = "Automation")]
        yes: bool,
    },
    /// Show what is installed on the TV, your Home app and the root access.
    Status {
        #[command(flatten)]
        output: Output,
    },
    /// Test the TV with a probe app. Add --root to test root access.
    #[command(
        after_help = "Enable Developer Mode on the TV and restart it first.\n\nThe check installs the probe app through SDB and removes it.\n\n  tizenforge check\n  tizenforge check 192.0.2.50"
    )]
    Check {
        #[command(flatten)]
        root: Root,
        /// TV address. Defaults to the saved address
        address: Option<String>,
    },
    /// Write a diagnostic report without personal addresses. Add --root for logs.
    Report {
        #[command(flatten)]
        root: Root,
        /// Output file for the report
        #[arg(long)]
        out: Option<String>,
    },
    /// Install an Android app, a TV package or a TizenForge tool.
    #[command(
        after_help = "Examples:\n  tizenforge install app.apk\n  tizenforge install launcher\n  tizenforge install ssh\n\nTools: launcher, ssh-user, ssh-root, firewall, atl, system, system-root,\npython3, strace, hdmi, usb-ethernet\n\nAndroid apps, Launcher and ssh-user need no root.\nssh-root, firewall, system-root, hdmi and usb-ethernet need root."
    )]
    Install {
        #[command(flatten)]
        output: Output,
        #[command(flatten)]
        root: Root,
        /// An APK, TPK, WGT or tool name such as launcher or ssh
        #[arg(value_name = "PACKAGE")]
        wgt: String,
        /// Start services with the TV. Requires --root
        #[arg(long, requires = "root", conflicts_with = "no_autostart")]
        autostart: bool,
        /// Install without enabling startup services
        #[arg(long)]
        no_autostart: bool,
        /// Use a public key file for SSH. Requires --root
        #[arg(long = "ssh-key", value_name = "FILE", requires = "root", help_heading = "Automation")]
        ssh_keys: Vec<String>,
        /// Additional APKs for a split installation
        splits: Vec<String>,
        /// Build the APK wrapper locally with Nix
        #[arg(long, help_heading = "Developer options")]
        build: bool,
        /// Sign with certificates here
        #[arg(long = "sign-dir", env = "TV_SIGN_DIR", help_heading = "Developer options", hide_env_values = true, value_name = "DIR")]
        sign_dir: Option<String>,
        /// Runtime flake for --build
        #[arg(long, env = "TV_ATL", default_value = apk::DEFAULT_ATL, help_heading = "Developer options", hide_default_value = true, hide_env_values = true)]
        atl: String,
    },
    /// Convert an APK (and optional split APKs) into a TPK file without connecting to the TV.
    #[command(
        after_help = "Examples:\n  tizenforge wrap app.apk\n  tizenforge wrap app.apk -o app.tpk\n  tizenforge wrap base.apk split1.apk split2.apk"
    )]
    Wrap {
        #[command(flatten)]
        output: Output,
        /// Base APK file to wrap
        #[arg(value_name = "APK")]
        apk: String,
        /// Additional APKs for a split app
        splits: Vec<String>,
        /// Output TPK path. Defaults to <package>.tpk in the current folder
        #[arg(short, long = "output", value_name = "FILE")]
        out: Option<String>,
        /// Sign with certificates here
        #[arg(long = "sign-dir", env = "TV_SIGN_DIR", help_heading = "Developer options", hide_env_values = true, value_name = "DIR")]
        sign_dir: Option<String>,
    },
    /// Remove a package and its data. Uses root when the TV has it.
    #[command(after_help = "Examples:\n  tizenforge uninstall ssh\n  tizenforge uninstall org.smarttube.stable")]
    Uninstall {
        #[command(flatten)]
        output: Output,
        /// A tool name such as ssh, or a package ID
        package: String,
    },
    /// Build and start an app. Logs, exit codes, keys and screenshots need root.
    #[command(
        after_help = "Examples:\n  tizenforge run .\n  tizenforge run app.apk\n  tizenforge run --root . --keys down,screenshot,back"
    )]
    Run {
        #[command(flatten)]
        output: Output,
        #[command(flatten)]
        root: Root,
        /// A flake, TPK, APK or installed package ID
        target: String,
        /// Start an installed package by name or ID
        #[arg(long)]
        installed: bool,
        /// Build the APK wrapper locally with Nix
        #[arg(long, help_heading = "Developer options")]
        build: bool,
        /// Build local changes with Cargo
        #[arg(long, conflicts_with_all = ["installed", "build"], help_heading = "Developer options")]
        dev: bool,
        /// Wait before sending keys or stopping
        #[arg(long, default_value_t = 5.0, help_heading = "Testing with --root")]
        seconds: f64,
        /// Keys, pauses and screenshots separated by commas
        #[arg(long, default_value = "", help_heading = "Testing with --root", hide_default_value = true)]
        keys: String,
        /// Leave the app open
        #[arg(long, help_heading = "Testing with --root")]
        keep: bool,
        /// Save logs and screenshots here
        #[arg(long, help_heading = "Testing with --root")]
        out: Option<String>,
        /// Pass extra arguments to nix build
        #[arg(long = "nix-args", default_value = "", help_heading = "Developer options", hide_default_value = true, value_name = "ARGS")]
        nix_args: String,
        /// Sign with certificates here
        #[arg(long = "sign-dir", env = "TV_SIGN_DIR", help_heading = "Developer options", hide_env_values = true, value_name = "DIR")]
        sign_dir: Option<String>,
        /// Runtime flake for --build
        #[arg(long, env = "TV_ATL", default_value = apk::DEFAULT_ATL, help_heading = "Developer options", hide_default_value = true, hide_env_values = true)]
        atl: String,
    },
    /// Read app or system logs. Needs root.
    Log {
        /// Tool name or package ID. With --dlog, its arguments
        #[arg(value_name = "APP")]
        args: Vec<String>,
        /// Print the kernel log (dmesg)
        #[arg(long, conflicts_with = "dlog")]
        kernel: bool,
        /// Print the platform log with dlogutil
        #[arg(long)]
        dlog: bool,
        /// Print new lines until Ctrl-C
        #[arg(long, conflicts_with = "dlog")]
        follow: bool,
        /// Show this many lines from each file
        #[arg(long, default_value_t = 100)]
        lines: usize,
    },
    /// Send remote keys to the active app. Needs root.
    Key {
        #[command(flatten)]
        output: Output,
        /// Keys, pauses and screenshots separated by commas
        keys: String,
        /// Save screenshots here
        #[arg(long)]
        out: Option<String>,
    },
    /// Save the TV screen as a PNG. Needs root.
    Screenshot {
        #[command(flatten)]
        output: Output,
        /// Output PNG. Defaults to the screenshot cache
        file: Option<String>,
        /// Capture a native app by ID, including GL windows
        #[arg(long)]
        app: Option<String>,
    },
    /// Run one shell command on the TV. Needs root.
    Exec {
        /// The shell command
        script: String,
    },
    /// Copy files to a folder on the TV. Needs root.
    Push {
        #[command(flatten)]
        output: Output,
        #[arg(required = true, num_args = 2.., value_name = "FILES... FOLDER")]
        args: Vec<String>,
    },
    /// Copy a file from the TV. Needs root.
    Pull {
        #[command(flatten)]
        output: Output,
        /// The path of the file on the TV
        remote: String,
        /// The local path for the copy
        local: String,
    },
    /// Reserve the TV for the duration of a command.
    Lock {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "COMMAND")]
        cmd: Vec<String>,
    },
    /// Open a shell on the TV, with root if SSH (Root) runs.
    #[command(
        after_help = "Examples:\n  tizenforge ssh\n  tizenforge ssh --user df -h\n\nSetup copies your SSH public keys. You can add a key in the SSH app on the TV."
    )]
    Ssh {
        /// Connect to SSH (User), without root, on port 2222
        #[arg(long, conflicts_with = "root")]
        user: bool,
        /// Connect to SSH (Root) on port 22
        #[arg(long)]
        root: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, value_name = "ARGS")]
        args: Vec<String>,
    },
    /// Show or change the apps of the Home button and of the TV start.
    #[command(
        after_help = "Examples:\n  tizenforge home\n  tizenforge home set launcher           # Home button and TV start (root)\n  tizenforge home set --boot launcher    # only the TV start, without root\n  tizenforge home set samsung"
    )]
    Home {
        #[command(flatten)]
        output: Output,
        #[arg(value_parser = ["get", "set"], default_value = "get")]
        action: String,
        /// Tool name, app ID or samsung, for set
        target: Option<String>,
        /// Change only the app that the TV opens at its start. Needs no root
        #[arg(long, conflicts_with = "tv")]
        boot: bool,
        /// Replace Startup itself as the TV Home app
        #[arg(long)]
        tv: bool,
    },
    /// Read or change TV settings. Needs root.
    Vconf {
        #[command(flatten)]
        output: Output,
        #[arg(value_parser = ["get", "set"])]
        action: String,
        /// Keys to read, or a type and key-value pairs to set
        #[arg(required = true, num_args = 1.., value_name = "ARGUMENTS")]
        args: Vec<String>,
    },
    /// Turn the TV on or off, or restart it.
    #[command(
        after_help = "on       Turn the TV on over the network. From standby it needs root\noff      Press the power key, so that the TV goes to standby. Needs root\nreboot   Restart the TV and wait for its Home app. Needs root"
    )]
    Power {
        #[command(flatten)]
        output: Output,
        #[arg(value_parser = ["on", "off", "reboot"])]
        action: String,
        /// MAC address for Wake-on-LAN, if not yet known
        #[arg(long)]
        mac: Option<String>,
    },
    /// Print the completion script for your shell.
    #[command(
        after_help = "Load it in the present shell:\n  source <(tizenforge completions bash)\n\nFor fish:\n  tizenforge completions fish | source"
    )]
    Completions {
        /// bash, elvish, fish, powershell or zsh
        #[arg(hide_possible_values = true)]
        shell: clap_complete::Shell,
    },
}

/// The command line with the grouped index as its help.
pub fn command() -> clap::Command {
    Args::command().help_template(help_index())
}

pub fn parse() -> Args {
    let matches = command().get_matches();
    Args::from_arg_matches(&matches).unwrap_or_else(|error| error.exit())
}

/// Adds the styles to the index. clap removes them when the output is not a terminal.
fn help_index() -> String {
    let paint = |style: &clap::builder::styling::Style, text: &str| format!("{style}{text}{style:#}");
    let line = |line: &str| match line.strip_prefix("  ") {
        Some(entry) if !entry.starts_with([' ', '{']) => {
            let end = entry.find("  ").unwrap_or(entry.len());
            format!("  {}{}", paint(STYLES.get_literal(), &entry[..end]), &entry[end..])
        }
        None if !line.is_empty() && !line.contains(['{', '\'']) => paint(STYLES.get_header(), line),
        _ => line.to_string(),
    };
    include_str!("cli/help.txt").lines().map(line).collect::<Vec<_>>().join("\n")
}

pub fn print_json<T: Serialize>(value: &T) -> Result<()> {
    let mut buffer = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut buffer, serde_json::ser::PrettyFormatter::with_indent(b" "));
    value.serialize(&mut serializer).map_err(|error| Error::message(error.to_string()))?;
    buffer.push(b'\n');
    std::io::stdout().write_all(&buffer)?;
    Ok(())
}

/// The address from `--host`.
static HOST: OnceLock<String> = OnceLock::new();

pub fn require_host() -> Result<String> {
    if let Some(host) = HOST.get() {
        return Ok(host.clone());
    }
    match std::env::var("TV_HOST") {
        Ok(host) if !host.trim().is_empty() => Ok(host),
        _ => crate::config::saved_host()
            .ok_or_else(|| Error::message("tizenforge has no TV address. Save one with a check of the TV:\n  tizenforge check <ADDRESS>")),
    }
}

// A log that follows takes the lock for each read, so other commands can use the TV between the reads.
fn needs_lock(command: &Commands) -> bool {
    !matches!(
        command,
        Commands::Lock { .. } | Commands::Ssh { .. } | Commands::Completions { .. } | Commands::Wrap { .. } | Commands::Log { follow: true, .. }
    )
}

pub fn dispatch(args: Args) -> Result<i32> {
    if let Some(host) = args.host.as_deref().map(str::trim).filter(|host| !host.is_empty()) {
        let _ = HOST.set(host.to_string());
    }
    let _guard = if needs_lock(&args.command) { Some(lock::exclusive()?) } else { None };
    dispatch_unlocked(args)
}

/// The client of a command that also works without root. `--root` must give root.
fn open(root: Root) -> Result<Session> {
    let host = tv_host()?;
    if root.root { crate::bootstrap::root_session(&host) } else { Ok(Session::new(host)) }
}

/// The client of a command that always needs root, or that uses root when the TV has it.
fn rooted() -> Result<Session> {
    tv_host().map(Session::with_root)
}

/// A session for install. It can start the root setup during the install question.
fn install_session(root: Root) -> Result<Session> {
    let host = match require_host() {
        Ok(host) => host,
        Err(missing) if !crate::setup::ui::interactive() => return Err(missing),
        Err(_) => first_host()?,
    };
    if root.root { Ok(Session::with_root(host)) } else { Ok(Session::new(host)) }
}

/// Asks for the address of the TV and checks that the TV can run TizenForge. It saves only the address of a TV that passes.
fn first_host() -> Result<String> {
    let host = crate::setup::resolve_host(None)?;
    let session = Session::new(host.clone());
    crate::setup::check_link(&host, &session)?;
    eprintln!("Checking the TV over SDB. TizenForge installs a probe app briefly and removes it.");
    let mut findings = check::run(&session);
    findings.retain(|finding| finding.status != check::Status::NotChecked);
    check::eprint(&findings);
    check::require(&findings)?;
    eprintln!();
    crate::config::save_host(&host)?;
    Ok(host)
}

/// The address of the TV. On a PC that has none, this asks for it, checks the connection and saves it.
fn tv_host() -> Result<String> {
    let missing = match require_host() {
        Ok(host) => return Ok(host),
        Err(error) => error,
    };
    if !crate::setup::ui::interactive() {
        return Err(missing);
    }
    let host = crate::setup::resolve_host(None)?;
    crate::setup::check_link(&host, &Session::new(host.clone()))?;
    crate::config::save_host(&host)?;
    Ok(host)
}

/// The TizenForge package with this name, for example `firewall`, or `atl@0.1.0` for one release.
fn named_package(name: &str) -> Option<Package> {
    let (name, version) = name.split_once('@').map_or((name, None), |(name, version)| (name, Some(version)));
    let mut package = manifest::find(name).ok()?.clone();
    if let Some(version) = version {
        // The version is a part of the download address and of a folder name.
        if version.is_empty() || !version.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')) {
            return None;
        }
        package.version = version.into();
    }
    Some(package)
}

/// Downloads and installs one TizenForge package.
fn install_named(session: &Session, package: &Package, options: &install::Options, ssh_keys: &[String], output: Output) -> Result<()> {
    if let Some(missing) = ssh_keys.iter().find(|file| !Path::new(file).is_file()) {
        return Err(Error::message(format!("the key file {missing} does not exist")));
    }
    if package.name == "ssh-root" && install::pkgmgr_has(session, crate::setup::OLD_SSH_ID)? {
        return Err(Error::message(
            "the TV has the SSH package of TizenForge 0.1.0, which uses the same port. Run `tizenforge setup` to update TizenForge, or remove the old package with `tizenforge uninstall io.github.tizenforge.sshd`",
        ));
    }
    check::before_install(session, package)?;
    let path = Sources::default().obtain(&manifest::manifest().owner, package)?;
    eprintln!("  Installing {}…", package.title);
    let key_files: Vec<std::path::PathBuf> = ssh_keys.iter().map(Into::into).collect();
    let staged = (!key_files.is_empty()).then_some(key_files.as_slice());
    let ask_keys = key_files.is_empty() && options.confirm.is_some();
    let out =
        install::install_or_ask(session, &path, options, || crate::bootstrap::acquire_root_session(session.host(), staged, ask_keys))?;
    // Home selection is a separate choice. Report the completed install first.
    if output.human() {
        let version = crate::setup::source::tpk_version(&path).unwrap_or_default();
        writeln!(std::io::stdout(), "{}", output::installed(&package.title, &version))?;
    }
    if package.name == "launcher"
        && let Err(error) = crate::home::offer(session, &package.id, &package.title, options.confirm)
    {
        eprintln!("The Launcher is installed, but the Home screen did not change: {error}");
    }
    if let Some(login) = package.ssh() {
        // The install can set up root after `session` opened without it.
        let rooted = Session::with_root(session.host());
        let session = if login == manifest::ROOT { &rooted } else { session };
        let keys: Vec<std::path::PathBuf> = ssh_keys.iter().map(Into::into).collect();
        if !keys.is_empty() {
            crate::setup::copy_keys(session, package, &keys)
                .map_err(|error| Error::message(format!("{} is installed, but the key was not copied: {error}", package.title)))?;
        }
        // The app of SSH (User) starts its service without root, and only `--root` can read its state.
        let running = if !session.has_root()? {
            login == manifest::USER
        } else {
            session
                .read(&format!("app_launcher -r {} 2>/dev/null; true", format_args!("{}.service", package.id)))?
                .contains("result: running")
        };
        if running && login == manifest::USER && keys.is_empty() {
            eprintln!("To pair this PC, open SSH (User) on the TV. The app also starts the service. Then run `tizenforge ssh --user`.");
        } else if running {
            eprintln!("{}", crate::setup::pairing(package));
        } else {
            eprintln!("{} does not run. To start it, now and with the TV:\n  tizenforge install --root {}", package.title, package.name);
        }
    }
    if !output.human() {
        print_json(&out)?;
    }
    Ok(())
}

/// The TizenForge package that the argument of `install` names. A file wins over a name, but a folder does not.
fn package_of_argument(folder: &Path, argument: &str) -> Option<Package> {
    if folder.join(argument).is_file() { None } else { named_package(argument) }
}

/// Asks for one of the two SSH packages when the argument is `ssh`.
fn choose_ssh(argument: String, command: &str) -> Result<String> {
    if argument == "ssh" { Ok(crate::setup::ui::choose_ssh(command)?.into()) } else { Ok(argument) }
}

/// An error in an option of `setup`, which is not an error in the TV or the setup.
fn setup_option(error: Error) -> Error {
    Error::usage(error.to_string())
}

/// The package ID of an argument, which can also be a name such as `firewall`. A package ID has a dot, and a name has none.
fn package_id(argument: &str) -> String {
    let name = if argument.contains(['.', '@']) { None } else { named_package(argument) };
    name.map_or_else(|| argument.to_string(), |package| package.id)
}

/// Keeps the TV usable after the uninstall of a package that others need. Returns false when the user cancels.
fn prepare_uninstall(host: &Session, id: &str, ask: Option<install::Confirm>) -> Result<bool> {
    let is = |name: &str| manifest::find(name).is_ok_and(|package| package.id == id);
    if is("atl") {
        let apps = apk::wrappers(host)?;
        if !apps.is_empty() {
            eprintln!("These Android apps do not start without the Android runtime:\n  {}", apps.join("\n  "));
            if let Some(ask) = ask {
                return ask("Remove the runtime?");
            }
        }
    }
    if is("ssh-root") {
        eprintln!(
            "SSH (Root) gives tizenforge root on the TV. Without it, these commands stop working: exec, home set, key, log, power off, power reboot, pull, push, screenshot and vconf."
        );
        if let Some(ask) = ask {
            return ask("Remove SSH (Root)?");
        }
    }
    if is("launcher") || is("system") {
        if host.has_root()? {
            crate::home::leave(host, id)?;
        } else if is("system") {
            return Err(Error::message(
                "the uninstall of System needs root to restore the Home app. Remove the setup instead:\n  tizenforge teardown",
            ));
        } else if let Err(error) = leave_home_as_user(host.host(), id) {
            eprintln!(
                "tizenforge cannot check the Home app: {error}\nIf the Launcher is your Home app, the TV can fail to open a home screen after a restart."
            );
            if let Some(ask) = ask {
                return ask("Remove the Launcher?");
            }
        }
    }
    Ok(true)
}

/// The owner can write the boot settings of the Home app over SSH (User).
fn leave_home_as_user(address: &str, id: &str) -> Result<()> {
    let user = crate::session::UserSession::new(address);
    if !user.has_user()? {
        return Err(Error::message("SSH (User) does not log in. Install it with `tizenforge install ssh-user`"));
    }
    crate::home::leave(&user, id)
}

/// The question of a command, or `None` without a terminal.
fn confirm() -> Option<crate::install::Confirm> {
    crate::setup::ui::interactive().then_some(|question| crate::setup::ui::yes_no(question, false))
}

fn dispatch_unlocked(args: Args) -> Result<i32> {
    match args.command {
        Commands::Setup { address, dry_run, no_root, with, on_failure, yes, ssh_keys, from_source, flakes, packages } => {
            let address = crate::setup::resolve_host(address).map_err(setup_option)?;
            let mut sources = crate::setup::source::Sources { from_source, folder: packages.map(Into::into), ..Default::default() };
            for flake in &flakes {
                let (name, reference) = crate::setup::source::parse_flake(flake).map_err(setup_option)?;
                sources.flakes.insert(name, reference);
            }
            let optional = with.map(|names| {
                let names = names.into_iter().filter(|name| !name.is_empty() && name != "none");
                names.map(|name| choose_ssh(name, "setup --with")).collect::<Result<Vec<_>>>()
            });
            let optional = optional.transpose().map_err(setup_option)?;
            let options = crate::setup::Options {
                optional,
                sources,
                dry_run,
                on_failure,
                no_root,
                ssh_keys: (!ssh_keys.is_empty()).then(|| ssh_keys.into_iter().map(Into::into).collect()),
                yes,
            };
            crate::setup::setup(address, &options)
        }
        Commands::Teardown { address, dry_run, all, apps, yes } => {
            let address = crate::setup::resolve_host(address)?;
            crate::setup::teardown(address, all, dry_run, yes, apps)
        }
        Commands::Completions { shell } => {
            clap_complete::generate(shell, &mut command(), "tizenforge", &mut std::io::stdout());
            Ok(0)
        }
        Commands::Status { output } => {
            let status = crate::status::read(&rooted()?)?;
            output.print(&status, || status.summary())?;
            Ok(0)
        }
        Commands::Check { root, address } => {
            let address = crate::setup::resolve_host(address)?;
            let session = if root.root { Session::with_root(address.clone()) } else { Session::new(address.clone()) };
            crate::setup::check_link(&address, &session)?;
            crate::config::save_host(&address)?;
            let findings = check::run_with_root(&session, root.root);
            println!("Checked the TV at {address}:");
            println!();
            check::print(&findings);
            println!();
            println!("{}", check::summary(&findings));
            if check::android_works(&findings) {
                println!("Install an Android app with `tizenforge install app.apk`.");
            }
            Ok(i32::from(check::require(&findings).is_err()))
        }
        Commands::Report { out, root } => {
            let path = crate::report::report(require_host().ok(), out.map(Into::into), root.root)?;
            crate::report::print_done(&path);
            Ok(0)
        }
        Commands::Ssh { user, root, args } => {
            let selection = if user { Some(manifest::USER) } else { root.then_some(manifest::ROOT) };
            crate::setup::ssh(&require_host()?, selection, &args)
        }
        Commands::Lock { cmd } => {
            let mut command: Vec<String> = cmd;
            if command.first().map(String::as_str) == Some("--") {
                command.remove(0);
            }
            let command: Vec<OsString> = command.into_iter().map(OsString::from).collect();
            lock::run_locked(&command)
        }
        Commands::Exec { script } => {
            let session = rooted()?;
            let output = session.run_output(&script, 300)?;
            std::io::stdout().write_all(&output.stdout)?;
            std::io::stderr().write_all(&output.stderr)?;
            Ok(output.code)
        }
        Commands::Push { output, args } => {
            let session = rooted()?;
            let folder = args[args.len() - 1].clone();
            let mut names = Vec::new();
            for local in &args[..args.len() - 1] {
                let data = fs::read(local)?;
                let name = Path::new(local)
                    .file_name()
                    .and_then(|name| name.to_str())
                    .ok_or_else(|| Error::message(format!("invalid file name: {local}")))?;
                let remote = format!("{}/{}", folder.trim_end_matches('/'), name);
                session.push(&data, &remote, 0o644)?;
                names.push(name.to_string());
            }
            output
                .print(&names, || format!("Copied {} to {}", crate::setup::ui::count(names.len() as u64, "file"), output::line(&folder)))?;
            Ok(0)
        }
        Commands::Pull { output, remote, local } => {
            let session = rooted()?;
            let digest = session.pull(&remote, &local)?;
            output.print(&digest, || format!("Saved {}\n  SHA-256: {digest}", output::line(&local)))?;
            Ok(0)
        }
        Commands::Power { output, action, mac } => {
            let session = rooted()?;
            match action.as_str() {
                "on" => {
                    let result = power::wake(&session, mac.as_deref(), 120)?;
                    output.print(&result, || match (result.woke, result.state_known, result.method) {
                        (true, _, Some(power::WakeMethod::PowerService)) => "The TV is on. The power service turned it on.".into(),
                        (true, _, _) => "The TV is on. Wake-on-LAN worked.".into(),
                        (false, true, _) => "The TV was already on. No Wake-on-LAN was sent.".into(),
                        (false, false, _) => "The TV answers, so no Wake-on-LAN was sent. If the screen is dark, use the remote.".into(),
                    })?;
                }
                "off" => {
                    let result = power::power_off(&session, 60)?;
                    output.print(&result, || {
                        if result.off { "The TV is in standby." } else { "The TV did not answer. No key was sent." }.into()
                    })?;
                }
                "reboot" => {
                    let result = power::reboot(&session, 600)?;
                    output.print(&result, || "The TV restarted and the Home app is running.".into())?;
                }
                other => return Err(Error::message(format!("unknown power action: {other}"))),
            }
            Ok(0)
        }
        Commands::Home { output, action, target, boot, tv } => {
            let session = rooted()?;
            let target = match (action.as_str(), target) {
                ("get", None) if boot || tv => return Err(Error::message("--boot and --tv need `home set`")),
                ("get", None) => None,
                ("get", Some(_)) => return Err(Error::message("home get takes no app. To change Home, use `tizenforge home set <APP>`")),
                (_, Some(target)) if target == "samsung" => Some(crate::setup::SAMSUNG_HOME.to_string()),
                (_, Some(target)) => Some(package_id(&target)),
                (_, None) => {
                    return Err(Error::message(
                        "home set needs an app, for example:\n  tizenforge home set launcher\n  tizenforge home set samsung",
                    ));
                }
            };
            if let Some(target) = &target {
                validate_id("app ID", target)?;
            }
            let root = session.has_root()?;
            if let Some(target) = target.as_ref().filter(|_| !boot && !root) {
                return Err(Error::message(format!(
                    "a change of the Home button needs root. {}\nWithout root, you can change only the app that the TV opens at its start:\n  tizenforge home set --boot {target}",
                    crate::hint::GET_ROOT
                )));
            }
            let user = crate::session::UserSession::new(session.host());
            let host: &dyn Host = if root { &session } else { &user };
            if !root && !user.has_user()? {
                return Err(Error::message(
                    "tizenforge uses the Home settings over SSH. Install SSH (User) and Python 3:\n  tizenforge install ssh-user\n  tizenforge install python3",
                ));
            }
            let state = match &target {
                None => home_control(host, &["get"])?,
                Some(target) if boot => home_control(host, &["set-boot", target])?,
                Some(target) if tv => home_control(host, &["set", target])?,
                Some(target) => match choose(host, &home_control(host, &["get"])?, target)? {
                    Some(state) => state,
                    None => home_control(host, &["set", target])?,
                },
            };
            let state = add_choice(host, state)?;
            output.print(&state, || output::home(&state, target.is_some()))?;
            Ok(0)
        }
        Commands::Vconf { output, action, args } => {
            let session = rooted()?;
            let result = match action.as_str() {
                "get" => vconf::get(&session, &args)?,
                "set" => {
                    let (kind, pairs) = args.split_first().ok_or_else(|| Error::message("vconf set needs a type and key-value pairs"))?;
                    vconf::set(&session, kind, pairs)?
                }
                _ => unreachable!(),
            };
            output.print(&result, || {
                result
                    .iter()
                    .map(|(key, entry)| format!("{} = {} ({})", output::line(key), output::line(&entry.value), output::line(&entry.kind)))
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
            Ok(0)
        }
        Commands::Install { output, wgt, splits, build, sign_dir, atl, root, autostart, no_autostart, ssh_keys } => {
            let wgt = if Path::new(&wgt).is_file() { wgt } else { choose_ssh(wgt, "install")? };
            let with_root = root.root;
            let session = install_session(root)?;
            let path = Path::new(&wgt);
            if !splits.is_empty() && (build || !apk::is_apk(path)?) {
                return Err(Error::message("split APKs need an .apk without --build"));
            }
            if apk::is_apk(path)? && !build {
                let apks: Vec<_> = std::iter::once(&wgt).chain(&splits).map(Into::into).collect();
                let result = apk::install_apk(&session, &apks, sign_dir.as_deref(), confirm())?;
                output.print(&result, || output::android(&result.package, &result.label, &result.version, result.runtime_installed))?;
            } else if apk::is_apk(path)? {
                let result = apk::install(&session, path, &atl, sign_dir.as_deref())?;
                output.print(&result, || output::android(&result.package, &result.package, "", result.atl.installed))?;
            } else {
                let named = package_of_argument(Path::new(""), &wgt);
                if !ssh_keys.is_empty() && named.as_ref().is_none_or(|package| package.ssh().is_none()) {
                    return Err(Error::message("--ssh-key needs `tizenforge install ssh-user` or `ssh-root`"));
                }
                let autostart = match (autostart, no_autostart) {
                    (true, _) => install::Autostart::On,
                    (_, true) => install::Autostart::Off,
                    // SSH (User) works without autostart, so its install does not ask for root.
                    _ if !with_root && named.as_ref().is_some_and(|package| package.ssh() == Some(manifest::USER)) => {
                        install::Autostart::Keep
                    }
                    _ => install::Autostart::Ask,
                };
                let options = install::Options { sign_dir: sign_dir.as_deref(), autostart, confirm: confirm() };
                match named {
                    Some(package) => install_named(&session, &package, &options, &ssh_keys, output)?,
                    None => {
                        let ask_keys = options.confirm.is_some();
                        let result = install::install_or_ask(&session, path, &options, || {
                            crate::bootstrap::acquire_root_session(session.host(), None, ask_keys)
                        })?;
                        output.print(&result, || {
                            let name = install::package_ids(path).map(|(id, _)| output::name(&id)).unwrap_or_else(|_| wgt.clone());
                            let version = crate::setup::source::tpk_version(path).unwrap_or_default();
                            output::installed(&name, &version)
                        })?;
                    }
                }
            }
            Ok(0)
        }
        Commands::Wrap { output, apk, splits, out, sign_dir } => {
            let path = Path::new(&apk);
            if !apk::is_apk(path)? {
                return Err(Error::message(format!("{} is not an APK file", path.display())));
            }
            let apks: Vec<_> = std::iter::once(&apk).chain(&splits).map(Into::into).collect();
            let result = apk::wrap_apk(&apks, out.as_deref().map(Path::new), sign_dir.as_deref())?;
            output.print(&result, || output::wrapped(&result.package, &result.label, &result.version, &result.output))?;
            Ok(0)
        }
        Commands::Log { args, kernel, dlog, follow, lines } => {
            let session = rooted()?;
            if dlog {
                logs::dlog(&session, &args, lines)?;
            } else if kernel {
                if !args.is_empty() {
                    return Err(Error::message("log --kernel takes no app"));
                }
                logs::kernel_log(&session, lines, follow)?;
            } else {
                let [package] = args.as_slice() else {
                    return Err(Error::message("log needs one package ID, or --kernel or --dlog"));
                };
                logs::app_log(&session, &package_id(package), lines, follow)?;
            }
            Ok(0)
        }
        Commands::Key { output, keys, out } => {
            let session = rooted()?;
            let out = out.map(std::path::PathBuf::from).unwrap_or_else(|| crate::paths::cache_dir().join("key"));
            let result = app::press_keys(&session, &keys, &out)?;
            output.print(&result, || {
                let mut summary = format!("Sent {}", crate::setup::ui::count(result.keys as u64, "key"));
                for file in &result.screenshots {
                    summary.push_str(&format!("\n  Screenshot: {}", output::line(file)));
                }
                summary
            })?;
            Ok(0)
        }
        Commands::Screenshot { output, file, app } => {
            let session = rooted()?;
            let file = file.map(std::path::PathBuf::from).unwrap_or_else(|| {
                let time = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|time| time.as_secs()).unwrap_or(0);
                crate::paths::cache_dir().join("screenshots").join(format!("{time}.png"))
            });
            let path = app::take_screenshot(&session, app.as_deref(), &file)?;
            output.print(&json!({ "screenshot": path }), || format!("Saved {}", output::line(&path)))?;
            Ok(0)
        }
        Commands::Uninstall { output, package } => {
            let package = package_id(&choose_ssh(package, "uninstall")?);
            let session = rooted()?;
            if !prepare_uninstall(&session, &package, confirm())? {
                eprintln!("Nothing was removed.");
                return Ok(1);
            }
            let result = install::uninstall(&session, &package)?;
            output.print(&result, || format!("{} Removed {}", crate::setup::ui::success(), output::name(&package)))?;
            Ok(0)
        }
        Commands::Run { output, target, installed, build, dev, seconds, keys, keep, out, nix_args, sign_dir, atl, root } => {
            let session = open(root)?;
            let target = if installed { package_id(&target) } else { target };
            let out = out.unwrap_or_else(|| crate::paths::cache_dir().join("run").to_string_lossy().into_owned());
            let result =
                app::run_app(&session, &target, sign_dir.as_deref(), (installed, build, dev), seconds, &keys, keep, &out, &nix_args, &atl)?;
            let passed = app::run_passed(&result, keep) && result.error.is_none();
            output.print(&result, || output::run(&result, passed, &out))?;
            Ok(i32::from(!passed))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_that_use_the_tv_take_the_command_lock() {
        let command = |args: &[&str]| Args::try_parse_from(args).unwrap().command;
        assert!(needs_lock(&command(&["tizenforge", "install", "a.tpk"])));
        assert!(needs_lock(&command(&["tizenforge", "power", "on"])));
        assert!(!needs_lock(&command(&["tizenforge", "lock", "--", "true"])));
        assert!(needs_lock(&command(&["tizenforge", "home", "set", "org.example.home"])));
        assert!(matches!(
            command(&["tizenforge", "home", "set", "org.example.home"]),
            Commands::Home { action, target: Some(target), .. } if action == "set" && target == "org.example.home"
        ));
        assert!(matches!(
            command(&["tizenforge", "home", "get"]),
            Commands::Home { action, target: None, .. } if action == "get"
        ));
        assert!(needs_lock(&command(&["tizenforge", "log", "org.example.one"])));
        assert!(!needs_lock(&command(&["tizenforge", "log", "org.example.one", "--follow"])));
        assert!(matches!(
            command(&["tizenforge", "vconf", "get", "db/a", "db/b"]),
            Commands::Vconf { action, args, .. }
                if action == "get" && args.len() == 2 && args[0] == "db/a" && args[1] == "db/b"
        ));
    }

    #[test]
    fn only_the_commands_that_work_both_ways_have_a_root_flag() {
        let parses = |line: &str| Args::try_parse_from(line.split(' ')).is_ok();
        for line in ["install --root a.tpk", "run --root .", "check --root", "report --root", "ssh --root"] {
            assert!(parses(&format!("tizenforge {line}")), "{line}");
        }
        for line in ["exec --root id", "log --root a.b", "key --root up", "home --root", "vconf --root get a", "uninstall --root a.b"] {
            assert!(!parses(&format!("tizenforge {line}")), "{line}");
        }
        let session = Session::new("192.0.2.1");
        assert!(!session.has_root().unwrap());
        assert!(session.run("true", 5, false).unwrap_err().to_string().contains("--root"));
        assert!(session.pull_file("/x", 5, true, 5).unwrap_err().to_string().contains("--root"));
    }

    #[test]
    fn the_host_option_works_before_and_after_the_command() {
        let host = |line: &str| Args::try_parse_from(line.split(' ')).unwrap().host;
        assert_eq!(host("tizenforge --host 192.0.2.5 status").as_deref(), Some("192.0.2.5"));
        assert_eq!(host("tizenforge home --host 192.0.2.5").as_deref(), Some("192.0.2.5"));
        assert_eq!(host("tizenforge status"), None);
    }

    #[test]
    fn autostart_needs_root_and_a_name_gives_a_package() {
        let parse = |args: &[&str]| Args::try_parse_from([&["tizenforge", "install"], args].concat()).is_ok();
        assert!(parse(&["ssh", "--root", "--autostart"]) && parse(&["ssh", "--no-autostart"]));
        assert!(!parse(&["ssh", "--autostart"]) && !parse(&["ssh", "--root", "--autostart", "--no-autostart"]));
        assert_eq!(named_package("ssh-user").unwrap().id, "io.github.tizenforge.sshd.user");
        assert!(named_package("ssh").is_none());
        assert_eq!(named_package("firewall").unwrap().id, "io.github.tizenforge.firewall");
        assert!(named_package("missing.tpk").is_none());
        let old = named_package("atl@0.1.0").unwrap();
        assert!(old.release_url("TizenForge", &old.asset()).ends_with("/v0.1.0/io.github.tizenforge.atl.tpk"));
        assert!(named_package("atl@").is_none() && named_package("atl@../x").is_none());
    }

    #[test]
    fn ssh_selects_the_user_and_passes_the_command() {
        let parse = |args: &[&str]| match Args::try_parse_from([&["tizenforge", "ssh"], args].concat()).unwrap().command {
            Commands::Ssh { user, root, args } => (user, root, args.join(" ")),
            _ => unreachable!(),
        };
        assert_eq!(parse(&[]), (false, false, String::new()));
        assert_eq!(parse(&["--user", "df", "-h"]), (true, false, "df -h".into()));
        assert_eq!(parse(&["--root", "-v", "ls", "--user"]), (false, true, "-v ls --user".into()));
        assert_eq!(parse(&["-L", "1:a:1"]), (false, false, "-L 1:a:1".into()));
        assert!(Args::try_parse_from(["tizenforge", "ssh", "--user", "--root"]).is_err());
    }

    #[test]
    fn a_folder_with_the_name_of_a_package_is_not_a_file() {
        let folder = tempfile::tempdir().unwrap();
        fs::create_dir(folder.path().join("launcher")).unwrap();
        fs::write(folder.path().join("firewall"), "").unwrap();
        assert_eq!(package_of_argument(folder.path(), "launcher").unwrap().name, "launcher");
        assert!(package_of_argument(folder.path(), "firewall").is_none());
    }

    #[test]
    fn a_tool_name_gives_its_package_id_and_an_id_stays() {
        assert_eq!(package_id("ssh-root"), "io.github.tizenforge.sshd.root");
        assert_eq!(package_id("usb-ethernet"), "io.github.tizenforge.addons.usb-ethernet");
        for same in ["org.smarttube.stable", "smarttube", "atl@0.1.0"] {
            assert_eq!(package_id(same), same);
        }
    }

    #[test]
    fn the_help_covers_every_command_and_fits_80_columns() {
        let mut command = command().term_width(80);
        let index = command.render_help().to_string();
        let names: Vec<String> = command.get_subcommands().map(|command| command.get_name().to_string()).collect();
        // The last line of the index describes `help`.
        for name in names.into_iter().filter(|name| name != "help") {
            assert!(index.lines().any(|line| line.starts_with(&format!("  {name} "))), "{name}");
            let help = command.find_subcommand_mut(&name).unwrap().render_help().to_string();
            assert!(help.lines().chain(index.lines()).all(|line| line.chars().count() <= 80), "{help}");
        }
    }

    #[test]
    fn ssh_passes_all_arguments() {
        let args = |line: &[&str]| match Args::try_parse_from(line).unwrap().command {
            Commands::Ssh { args, .. } => args,
            _ => panic!("not ssh"),
        };
        assert_eq!(args(&["tizenforge", "ssh", "df", "-h"]), ["df", "-h"]);
        assert_eq!(args(&["tizenforge", "ssh", "--", "python3", "-"]), ["python3", "-"]);
        assert_eq!(args(&["tizenforge", "ssh", "-v", "true"]), ["-v", "true"]);
    }

    #[test]
    fn log_command_lines_parse() {
        let command = |args: &[&str]| Args::try_parse_from(args).map(|args| args.command);
        assert!(matches!(
            command(&["tizenforge", "log", "org.example.one", "--follow", "--lines", "20"]).unwrap(),
            Commands::Log { args, kernel: false, dlog: false, follow: true, lines: 20, .. } if args == ["org.example.one"]
        ));
        assert!(matches!(
            command(&["tizenforge", "log", "--kernel"]).unwrap(),
            Commands::Log { args, kernel: true, follow: false, lines: 100, .. } if args.is_empty()
        ));
        assert!(matches!(
            command(&["tizenforge", "log", "--dlog", "--", "-v", "time"]).unwrap(),
            Commands::Log { args, dlog: true, .. } if args == ["-v", "time"]
        ));
        assert!(command(&["tizenforge", "log", "--dlog", "--follow"]).is_err());
        assert!(command(&["tizenforge", "log", "--dlog", "--kernel"]).is_err());
    }

    #[test]
    fn the_atl_reference_has_a_default_and_a_flag() {
        let command = |args: &[&str]| Args::try_parse_from(args).unwrap().command;
        let default = command(&["tizenforge", "install", "app.apk"]);
        assert!(matches!(default, Commands::Install { atl, .. } if atl == apk::DEFAULT_ATL || std::env::var("TV_ATL").is_ok()));
        assert!(matches!(
            command(&["tizenforge", "run", "app.apk", "--atl", "path:../android-translation-layer"]),
            Commands::Run { atl, .. } if atl == "path:../android-translation-layer"
        ));
        assert!(matches!(command(&["tizenforge", "install", "app.apk"]), Commands::Install { build: false, .. }));
        assert!(matches!(
            command(&["tizenforge", "install", "base.apk", "a.apk", "b.apk"]),
            Commands::Install { splits, .. } if splits == ["a.apk", "b.apk"]
        ));
        assert!(matches!(command(&["tizenforge", "run", "app.apk", "--build"]), Commands::Run { build: true, .. }));
        assert!(matches!(
            command(&["tizenforge", "wrap", "base.apk", "a.apk", "-o", "out.tpk"]),
            Commands::Wrap { apk, splits, out, .. } if apk == "base.apk" && splits == ["a.apk"] && out.as_deref() == Some("out.tpk")
        ));
    }
}
