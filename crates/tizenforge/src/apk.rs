//! Android apps through the Android Translation Layer (ATL): the wrapper TPK and the ATL runtime package.

use crate::error::{Error, Result};
use crate::install::{Autostart, Confirm, Options, install_package, restore_home};
use crate::session::{Host, quote as q};
use crate::setup::{check, manifest, source::Sources};
use serde::Serialize;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tizenforge_apk_wrapper::{ApkInfo, Device, INSTALLED_FILE, Installed, PACKAGE_METADATA, Refusal, decide};

pub const DEFAULT_ATL: &str = "github:tizenforge/android-translation-layer/tizen";
pub const RUNTIME_PACKAGE: &str = "io.github.tizenforge.atl";
pub const RUNTIME_ROOT: &str = "/opt/usr/apps/io.github.tizenforge.atl/shared/res";
/// The free space that stays after an install, as in TizenForge System.
const SPACE_RESERVE: u64 = 64 << 20;
const BUILD_ID: &str = "unsigned/shared/res/build-id";
/// The runtime version when SDB shows only that the runtime is there.
const UNKNOWN_VERSION: &str = "unknown";
/// The package ID of a wrapper is the Android package name. A wrapper has its APK as `shared/res/app/<package ID>.apk`.
const WRAPPERS_SCRIPT: &str = r#"for d in /opt/usr/apps/*; do p=${d##*/}; [ -f "$d/shared/res/app/$p.apk" ] && echo "$p"; done; true"#;

fn wrapper_apk(package: &str) -> String {
    format!("/opt/usr/apps/{package}/shared/res/app/{package}.apk")
}

/// Returns true when the package is the wrapper of an Android app.
pub fn is_wrapper(host: &dyn Host, package: &str) -> Result<bool> {
    host.exists(&wrapper_apk(package))
}

/// The app IDs in the output of `shell:0 applist`.
pub(crate) fn parse_applist(text: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split('\t').map(str::trim).filter(|field| !field.is_empty()).collect();
        let [_, second] = fields.as_slice() else { continue };
        if !second.starts_with('\'') || !second.ends_with('\'') {
            continue;
        }
        let id = second.trim_matches('\'');
        if crate::validate::valid_id(id) {
            ids.push(id.to_string());
        }
    }
    ids
}

/// The package IDs of the Android apps on the TV.
pub fn wrappers(host: &dyn Host) -> Result<Vec<String>> {
    if host.has_root()? {
        let output = host.run(WRAPPERS_SCRIPT, 30, true)?;
        return Ok(output.lines().map(str::trim).filter(|id| crate::validate::valid_id(id)).map(str::to_string).collect());
    }
    let text = host.sdb_service("shell:0 applist", 30)?;
    let mut ids = parse_applist(&text);
    ids.sort();
    ids.dedup();
    let folders = host.list("/opt/usr/apps")?;
    ids.retain(|id| folders.contains(id) && !["org.tizen.", "com.samsung.tv.", "com.samsung.tizen."].iter().any(|own| id.starts_with(own)));
    let paths: Vec<String> = ids.iter().map(|id| wrapper_apk(id)).collect();
    let present = host.exist_many(&paths)?;
    Ok(ids.into_iter().zip(present).filter_map(|(id, yes)| yes.then_some(id)).collect())
}

fn has_apk_extension(path: &Path) -> bool {
    path.extension().and_then(|value| value.to_str()).is_some_and(|value| value.eq_ignore_ascii_case("apk"))
}

/// Returns true for a file with the extension .apk. Such a file must be a ZIP file with `AndroidManifest.xml`.
pub fn is_apk(path: &Path) -> Result<bool> {
    if !has_apk_extension(path) {
        return Ok(false);
    }
    let file = File::open(path)?;
    let archive = zip::ZipArchive::new(file).map_err(|error| Error::message(format!("{} is not an APK: {error}", path.display())))?;
    let mut names = archive.file_names();
    let has_manifest = names.try_fold(false, |found, name| name.map(|name| found || name == "AndroidManifest.xml"));
    if !has_manifest.map_err(|error| Error::message(format!("{} is not an APK: {error}", path.display())))? {
        return Err(Error::message(format!("{} is not an APK: it has no AndroidManifest.xml", path.display())));
    }
    Ok(true)
}

/// Makes a relative path in a flake reference absolute, because `builtins.getFlake` accepts only absolute paths.
pub fn resolve_flake_ref(reference: &str, cwd: &Path) -> String {
    let absolute = |path: &str| -> PathBuf {
        let joined = cwd.join(path);
        fs::canonicalize(&joined).unwrap_or(joined)
    };
    if let Some(rest) = reference.strip_prefix("path:") {
        let (path, query) = rest.split_once('?').map_or((rest, None), |(path, query)| (path, Some(query)));
        if path.starts_with('/') {
            return reference.to_string();
        }
        let path = absolute(path).to_string_lossy().into_owned();
        return match query {
            Some(query) => format!("path:{path}?{query}"),
            None => format!("path:{path}"),
        };
    }
    if reference.starts_with('.') || reference.starts_with('/') {
        let path = absolute(reference);
        let scheme = if path.join(".git").exists() { "git+file://" } else { "path:" };
        return format!("{scheme}{}", path.to_string_lossy());
    }
    reference.to_string()
}

/// A Nix string literal. JSON escapes cover Nix except for the interpolation `${`.
pub fn nix_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string serializes").replace("${", "\\${")
}

/// The only place that knows the ATL interface for a wrapper. Keep it in step with `lib.wrapApk` of ATL.
pub fn wrapper_expr(atl: &str, apk: &Path) -> String {
    format!("(builtins.getFlake {}).lib.wrapApk {{ apk = /. + {}; }}", nix_string(atl), nix_string(&apk.to_string_lossy()))
}

pub fn wrapper_build_args(atl: &str, apk: &Path) -> Vec<String> {
    ["build", "--no-link", "--print-out-paths", "--impure", "--expr"]
        .iter()
        .map(|arg| arg.to_string())
        .chain([wrapper_expr(atl, apk)])
        .collect()
}

pub fn runtime_build_args(atl: &str) -> Vec<String> {
    ["build", "--no-link", "--print-out-paths"].iter().map(|arg| arg.to_string()).chain([format!("{atl}#default")]).collect()
}

/// Runs nix with the arguments and returns the output paths.
pub fn nix_build(args: &[String], extra: &[String]) -> Result<Vec<PathBuf>> {
    let mut command = Command::new("nix");
    command.args(args).args(extra).stdout(Stdio::piped());
    let output = command.output().map_err(|error| Error::message(format!("nix build failed: {error}")))?;
    if !output.status.success() {
        let code = output.status.code().map(|code| code.to_string()).unwrap_or_else(|| "signal".to_string());
        return Err(Error::message(format!("nix build failed with exit code {code}")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).split_whitespace().map(PathBuf::from).collect())
}

/// Returns the one .tpk file in the output paths.
pub fn single_tpk(paths: &[PathBuf], what: &str) -> Result<PathBuf> {
    let mut packages = Vec::new();
    for path in paths {
        if let Ok(entries) = fs::read_dir(path) {
            for entry in entries.flatten() {
                let entry_path = entry.path();
                if entry_path.extension().and_then(|value| value.to_str()) == Some("tpk") {
                    packages.push(entry_path);
                }
            }
        }
    }
    packages.sort();
    if packages.len() != 1 {
        return Err(Error::message(format!("{what} must build one .tpk file, and it builds {}", packages.len())));
    }
    Ok(packages.remove(0))
}

pub struct Runtime {
    pub tpk: PathBuf,
    pub build_id: String,
}

pub fn build_runtime(atl: &str, extra: &[String]) -> Result<Runtime> {
    let paths = nix_build(&runtime_build_args(atl), extra)?;
    let tpk = single_tpk(&paths, &format!("{atl}#default"))?;
    let file = paths.iter().map(|path| path.join(BUILD_ID)).find(|path| path.is_file());
    let file = file.ok_or_else(|| Error::message(format!("{atl}#default has no {BUILD_ID}")))?;
    let build_id = fs::read_to_string(&file)?.trim().to_string();
    if build_id.is_empty() {
        return Err(Error::message(format!("{} is empty", file.display())));
    }
    Ok(Runtime { tpk, build_id })
}

pub fn build_wrapper(atl: &str, apk: &Path, extra: &[String]) -> Result<PathBuf> {
    let apk = fs::canonicalize(apk)?;
    let paths = nix_build(&wrapper_build_args(atl, &apk), extra)?;
    single_tpk(&paths, &format!("the wrapper of {}", apk.display()))
}

/// What the TV has for an Android app.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TvState {
    /// The version of the ATL runtime, empty without a runtime, or `UNKNOWN_VERSION`.
    pub runtime: String,
    pub build_id: String,
    /// The free space for apps in bytes.
    pub free: Option<u64>,
    /// A package with the ID of the wrapper is on the TV.
    pub present: bool,
    /// This package is a wrapper.
    pub wrapper: bool,
    /// Another package that already contains the app.
    pub other: Option<String>,
    /// The file `apk.json` of the installed wrapper.
    pub installed: String,
    /// The state comes from SDB, which cannot read `apk.json`.
    pub sdb_only: bool,
}

fn state_script(package: &str) -> String {
    let entry = format!("key=\"{PACKAGE_METADATA}\" value=\"{package}\"");
    format!(
        r#"a=/opt/usr/apps; r={RUNTIME_ROOT}; p={p}
[ -d $r/atl ] && echo "runtime=$(sed -n '/<manifest/,/>/p' $a/{RUNTIME_PACKAGE}/tizen-manifest.xml 2>/dev/null | grep -o ' version="[^"]*"' | head -n 1 | cut -d '"' -f 2)"
echo "build=$(cat $r/build-id 2>/dev/null)"
echo "free=$(df -k /opt/usr 2>/dev/null | tail -n 1 | awk '{{print $4}}')"
[ -e "$a/$p" ] && echo "present=yes"
[ -f "$a/$p/shared/res/app/$p.apk" ] && echo "wrapper=yes"
grep -lF {entry} $a/*/tizen-manifest.xml 2>/dev/null | while read -r f; do d=${{f%/*}}; d=${{d##*/}}; [ "$d" = "$p" ] || echo "other=$d"; done
echo "installed=$(cat "$a/$p/{INSTALLED_FILE}" 2>/dev/null)"
echo "end=yes"
"#,
        p = q(package),
        entry = q(&entry),
    )
}

fn parse_state(text: &str) -> Result<TvState> {
    let mut state = TvState::default();
    let mut complete = false;
    for (key, value) in text.lines().filter_map(|line| line.split_once('=')) {
        let value = value.trim();
        match key {
            "runtime" => state.runtime = value.into(),
            "build" => state.build_id = value.into(),
            "free" => state.free = value.parse::<u64>().ok().map(|blocks| blocks * 1024),
            "present" => state.present = true,
            "wrapper" => state.wrapper = true,
            "other" => state.other = Some(value.into()),
            "installed" => state.installed = value.into(),
            "end" => complete = true,
            _ => {}
        }
    }
    if complete { Ok(state) } else { Err(Error::message("tizenforge cannot read the installed apps of the TV")) }
}

/// What SDB shows without root. It can test if a path exists, but it cannot read a file.
fn sdb_state(host: &dyn Host, package: &str) -> Result<TvState> {
    let paths = [format!("{RUNTIME_ROOT}/build-id"), wrapper_apk(package)];
    let found = host.exist_many(&paths)?;
    let (runtime, wrapper) = (found[0], found[1]);
    Ok(TvState {
        runtime: if runtime { UNKNOWN_VERSION.into() } else { String::new() },
        present: wrapper || crate::install::pkgmgr_has(host, package)?,
        wrapper,
        sdb_only: true,
        ..TvState::default()
    })
}

fn read_state(host: &dyn Host, package: &str) -> Result<TvState> {
    if host.has_root()? { parse_state(&host.read(&state_script(package))?) } else { sdb_state(host, package) }
}

/// Applies the rules of an install on the TV by TizenForge System.
fn check_rules(info: &ApkInfo, state: &TvState, size: u64) -> Result<()> {
    let id = &info.package;
    if let Some(other) = &state.other {
        return Err(Error::message(format!("{other} already contains {id}")));
    }
    if state.present && !state.wrapper {
        return Err(Error::message(format!("the Tizen app {id} has the name of this Android app")));
    }
    let installed = if state.present && state.sdb_only {
        eprintln!("tizenforge: {id} is on the TV. Without root, tizenforge cannot compare its version and signer with this file");
        None
    } else if state.present {
        let installed = Installed::from_json(&state.installed).ok_or_else(|| {
            Error::message(format!("the signer of the installed app is not known; run `tizenforge uninstall {id}` first"))
        })?;
        Some(installed)
    } else {
        None
    };
    decide(info, installed.as_ref(), &Device::TV).map_err(|refusal| {
        let hint = match refusal {
            Refusal::OtherSigner | Refusal::Downgrade { .. } => {
                format!("; `tizenforge uninstall {id}` removes it with its data, and then you can install this file")
            }
            _ => String::new(),
        };
        Error::message(format!("{id} cannot be installed: {refusal}{hint}"))
    })?;
    // The upload, the unpacked package and the compiled code are on the same file system.
    if state.free.is_some_and(|free| free < 3 * size + SPACE_RESERVE) {
        return Err(Error::message("the TV has too little free space"));
    }
    Ok(())
}

pub(crate) fn version_numbers(version: &str) -> Vec<u64> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

#[derive(Debug, PartialEq, Eq)]
enum RuntimeStep {
    Install,
    Offer,
    Keep,
}

/// A developer build has the version of a release, so an equal version stays.
fn runtime_step(tv: &str, pinned: &str) -> RuntimeStep {
    if tv.is_empty() {
        return RuntimeStep::Install;
    }
    if tv == UNKNOWN_VERSION {
        return RuntimeStep::Keep;
    }
    if version_numbers(tv) < version_numbers(pinned) { RuntimeStep::Offer } else { RuntimeStep::Keep }
}

/// Installs the pinned ATL runtime when the TV has none, and offers it when the TV has an older one.
fn ensure_release_runtime(host: &dyn Host, tv: &str, confirm: Option<Confirm>) -> Result<bool> {
    let package = manifest::find("atl")?;
    let install = match runtime_step(tv, &package.version) {
        RuntimeStep::Install => {
            check::before_install(host, package)?;
            eprintln!("tizenforge: the TV has no Android runtime, so tizenforge installs {} {}", package.title, package.version);
            true
        }
        RuntimeStep::Offer => match confirm {
            Some(ask) => ask(&format!(
                "The TV has the Android runtime {tv}. Install the version {}? You can go back with `tizenforge install atl@{tv}`.",
                package.version
            ))?,
            None => {
                eprintln!(
                    "tizenforge: the TV keeps the Android runtime {tv}. To install the version {}, run `tizenforge install atl`",
                    package.version
                );
                false
            }
        },
        RuntimeStep::Keep => false,
    };
    if install {
        let path = Sources::default().obtain(&manifest::manifest().owner, package)?;
        eprintln!("tizenforge: installing {} {}, which takes about one minute", package.title, package.version);
        install_package(host, &path, &Options::default())?;
    }
    Ok(install)
}

#[derive(Debug, Serialize)]
pub struct ApkResult {
    pub package: String,
    pub label: String,
    pub version: String,
    /// The command also installed the ATL runtime.
    pub runtime_installed: bool,
}

/// Makes the wrapper of an APK and its split APKs on this PC, and installs it. This needs no root and no Nix.
pub fn install_apk(host: &dyn Host, apks: &[PathBuf], sign_dir: Option<&str>, confirm: Option<Confirm>) -> Result<ApkResult> {
    let app = crate::apk_build::open(apks)?;
    let info = app.info();
    crate::install::validate_package_id(&info.package)?;
    tizenforge_apk_wrapper::package_id(&info.package)?;
    let mut size = 0;
    for apk in apks {
        size += fs::metadata(apk)?.len();
    }
    let state = read_state(host, &info.package)?;
    check_rules(info, &state, size)?;
    let runtime_installed = ensure_release_runtime(host, &state.runtime, confirm)?;
    let folder = tempfile::tempdir()?;
    let wrapper = folder.path().join(format!("{}.tpk", info.package));
    let built = crate::apk_build::build_wrapper(&app, RUNTIME_ROOT, &wrapper, sign_dir)?;
    eprintln!("tizenforge: installing {} {}", info.label, info.version_name);
    install_package(host, &wrapper, &Options::default())?;
    restore_home(host)?;
    Ok(ApkResult { package: built.package_id, label: built.label, version: info.version_name.clone(), runtime_installed })
}

#[derive(Debug, Serialize)]
pub struct WrapResult {
    pub package: String,
    pub label: String,
    pub version: String,
    pub output: PathBuf,
    pub size: u64,
}

/// Builds a signed wrapper TPK from an APK and its split APKs without connecting to the TV.
pub fn wrap_apk(apks: &[PathBuf], output: Option<&Path>, sign_dir: Option<&str>) -> Result<WrapResult> {
    let app = crate::apk_build::open(apks)?;
    let info = app.info();
    crate::install::validate_package_id(&info.package)?;
    tizenforge_apk_wrapper::package_id(&info.package)?;
    let output = output.map(PathBuf::from).unwrap_or_else(|| PathBuf::from(format!("{}.tpk", info.package)));
    let built = crate::apk_build::build_wrapper(&app, RUNTIME_ROOT, &output, sign_dir)?;
    Ok(WrapResult { package: built.package_id, label: built.label, version: info.version_name.clone(), output, size: built.size })
}

/// Returns true when the build ID on the TV is not the local one, also for text that is no build ID.
pub fn runtime_needs_install(tv: &str, local: &str) -> bool {
    let tv = tv.trim();
    tv.is_empty() || !tv.chars().all(|ch| ch.is_ascii_alphanumeric()) || tv != local.trim()
}

pub fn build_id_script() -> String {
    format!("cat {} 2>/dev/null; true", q(&format!("{RUNTIME_ROOT}/build-id")))
}

#[derive(Debug, Serialize)]
pub struct RuntimeState {
    pub build_id: String,
    pub installed: bool,
}

/// Installs the ATL runtime package when the TV has no runtime or another build. Without root, the build ID on the TV
/// is not readable, so this always installs it.
pub fn ensure_runtime(host: &dyn Host, runtime: &Runtime, sign_dir: Option<&str>) -> Result<RuntimeState> {
    let tv = if host.has_root()? { host.read(&build_id_script())? } else { String::new() };
    let installed = runtime_needs_install(&tv, &runtime.build_id);
    if installed {
        eprintln!("tizenforge: installing the ATL runtime {}", runtime.build_id);
        install_package(host, &runtime.tpk, &Options { sign_dir, ..Options::default() })?;
    }
    Ok(RuntimeState { build_id: runtime.build_id.clone(), installed })
}

/// Builds the wrapper TPK and the runtime, and installs the runtime if necessary. Returns the wrapper TPK.
pub fn prepare(host: &dyn Host, apk: &Path, atl: &str, sign_dir: Option<&str>, extra: &[String]) -> Result<(PathBuf, RuntimeState)> {
    let cwd = std::env::current_dir()?;
    let atl = resolve_flake_ref(atl, &cwd);
    let wrapper = build_wrapper(&atl, apk, extra)?;
    let runtime = build_runtime(&atl, extra)?;
    let state = ensure_runtime(host, &runtime, sign_dir)?;
    Ok((wrapper, state))
}

#[derive(Debug, Serialize)]
pub struct InstallResult {
    pub package: String,
    pub atl: RuntimeState,
    pub install: String,
}

pub fn install(host: &dyn Host, apk: &Path, atl: &str, sign_dir: Option<&str>) -> Result<InstallResult> {
    let (wrapper, atl) = prepare(host, apk, atl, sign_dir, &[])?;
    let (package, _) = crate::install::package_ids(&wrapper)?;
    let install = crate::install::install(host, &wrapper, &Options { sign_dir, autostart: Autostart::Keep, confirm: None })?;
    Ok(InstallResult { package, atl, install })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tizenforge_apk_wrapper::{Requests, Scheme, Signers};
    use zip::write::SimpleFileOptions;

    fn archive(folder: &Path, name: &str, entries: &[&str]) -> PathBuf {
        let path = folder.join(name);
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        for entry in entries {
            writer.start_file(*entry, SimpleFileOptions::default()).unwrap();
            writer.write_all(b"x").unwrap();
        }
        writer.finish().unwrap();
        path
    }

    #[test]
    fn an_apk_needs_the_extension_and_the_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(is_apk(&archive(tmp.path(), "a.apk", &["AndroidManifest.xml", "classes.dex"])).unwrap());
        assert!(is_apk(&archive(tmp.path(), "B.APK", &["AndroidManifest.xml"])).unwrap());
        assert!(!is_apk(&archive(tmp.path(), "a.tpk", &["AndroidManifest.xml"])).unwrap());
        let error = is_apk(&archive(tmp.path(), "c.apk", &["classes.dex"])).unwrap_err().to_string();
        assert!(error.contains("no AndroidManifest.xml"), "{error}");
        let text = tmp.path().join("d.apk");
        fs::write(&text, "text").unwrap();
        assert!(is_apk(&text).unwrap_err().to_string().contains("not an APK"));
    }

    #[test]
    fn relative_flake_paths_become_absolute() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(cwd.join("atl/.git")).unwrap();
        fs::create_dir_all(cwd.join("plain")).unwrap();
        let base = cwd.to_string_lossy();
        assert_eq!(resolve_flake_ref("path:atl", &cwd), format!("path:{base}/atl"));
        assert_eq!(resolve_flake_ref("path:./atl?dir=x", &cwd), format!("path:{base}/atl?dir=x"));
        assert_eq!(resolve_flake_ref("./atl", &cwd), format!("git+file://{base}/atl"));
        assert_eq!(resolve_flake_ref("plain", &cwd), "plain");
        assert_eq!(resolve_flake_ref("./plain", &cwd), format!("path:{base}/plain"));
        assert_eq!(resolve_flake_ref("path:/abs", &cwd), "path:/abs");
        assert_eq!(resolve_flake_ref(DEFAULT_ATL, &cwd), DEFAULT_ATL);
    }

    #[test]
    fn the_wrapper_build_calls_wrap_apk() {
        let args = wrapper_build_args("path:/src/atl", Path::new("/apps/my app.apk"));
        assert_eq!(
            args,
            [
                "build",
                "--no-link",
                "--print-out-paths",
                "--impure",
                "--expr",
                r#"(builtins.getFlake "path:/src/atl").lib.wrapApk { apk = /. + "/apps/my app.apk"; }"#,
            ]
        );
        assert_eq!(runtime_build_args(DEFAULT_ATL), ["build", "--no-link", "--print-out-paths", &format!("{DEFAULT_ATL}#default")]);
    }

    #[test]
    fn nix_strings_escape_quotes_and_interpolation() {
        assert_eq!(nix_string(r#"/a"b\c${d}"#), r#""/a\"b\\c\${d}""#);
    }

    #[test]
    fn the_runtime_installs_only_for_another_build() {
        assert!(!runtime_needs_install("0123abcd\n", "0123abcd"));
        assert!(runtime_needs_install("", "0123abcd"));
        assert!(runtime_needs_install("0123abce", "0123abcd"));
        assert!(runtime_needs_install("cat: no such file", "cat"));
        assert!(build_id_script().contains("/opt/usr/apps/io.github.tizenforge.atl/shared/res/build-id"));
    }

    fn info(version_code: u64) -> ApkInfo {
        ApkInfo {
            package: "org.example.app".into(),
            version_code,
            version_name: "1".into(),
            label: "App".into(),
            min_sdk: 21,
            target_sdk: 30,
            abis: vec!["armeabi-v7a".into()],
            watch: false,
            requests: Requests { install: false, remove: false },
            signers: Signers { scheme: Scheme::V2, certificates: vec![vec![1]], lineage: Vec::new() },
        }
    }

    fn with_app(info: &ApkInfo) -> TvState {
        let installed = Installed { package: info.package.clone(), version_code: info.version_code, signers: info.signers.clone() };
        TvState { present: true, wrapper: true, installed: installed.to_json(), free: Some(1 << 40), ..TvState::default() }
    }

    #[test]
    fn the_state_of_the_tv_must_be_complete() {
        let text =
            "runtime=0.1.0\nbuild=0123abcd\nfree=2048\npresent=yes\nwrapper=yes\nother=org.other\ninstalled={\"a\":\"b=c\"}\nend=yes\n";
        let state = parse_state(text).unwrap();
        assert_eq!((state.runtime.as_str(), state.build_id.as_str(), state.free), ("0.1.0", "0123abcd", Some(2 << 20)));
        assert_eq!((state.present, state.wrapper, state.other.as_deref()), (true, true, Some("org.other")));
        assert_eq!(state.installed, r#"{"a":"b=c"}"#);
        assert!(parse_state("runtime=0.1.0\n").is_err());
        assert!(parse_state("").is_err());
    }

    #[test]
    fn the_state_script_is_valid_shell() {
        let status = Command::new("sh").args(["-n", "-c", &state_script("org.example.app")]).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn an_install_on_the_pc_has_the_rules_of_system() {
        let refused = |info: &ApkInfo, state: &TvState| check_rules(info, state, 1).unwrap_err().to_string();
        assert!(check_rules(&info(2), &TvState::default(), 1).is_ok());
        assert!(check_rules(&info(2), &with_app(&info(1)), 1).is_ok());
        assert!(check_rules(&info(2), &with_app(&info(2)), 1).is_ok());
        assert!(refused(&info(1), &with_app(&info(2))).contains("newer version code 2"));
        let mut other = info(1);
        other.signers.certificates = vec![vec![2]];
        assert!(refused(&info(2), &with_app(&other)).contains("another signer"));
        let mut arm64 = info(1);
        arm64.abis = vec!["arm64-v8a".into()];
        assert!(refused(&arm64, &TvState::default()).contains("no native code"));
        let state = TvState { installed: String::new(), ..with_app(&info(1)) };
        assert!(refused(&info(2), &state).contains("not known"));
        assert!(refused(&info(2), &TvState { wrapper: false, ..with_app(&info(1)) }).contains("Tizen app"));
        assert!(refused(&info(2), &TvState { other: Some("org.other".into()), ..TvState::default() }).contains("org.other already"));
        assert!(refused(&info(2), &TvState { free: Some(1024), ..TvState::default() }).contains("free space"));
    }

    /// A TV without root. Each command that needs a shell fails.
    struct SdbHost {
        paths: Vec<String>,
        packages: Vec<&'static str>,
    }

    impl Host for SdbHost {
        fn run(&self, _script: &str, _timeout: u64, _check: bool) -> Result<String> {
            panic!("a command ran without root")
        }
        fn pull(&self, _remote: &str, _local: &str) -> Result<String> {
            panic!("a pull ran without root")
        }
        fn push(&self, _data: &[u8], _remote: &str, _mode: u32) -> Result<()> {
            panic!("a root push ran without root")
        }
        fn push_to_sdk_tmp(&self, _data: &[u8], _remote: &str, _mode: u32) -> Result<()> {
            Ok(())
        }
        fn sdb_service(&self, name: &str, _timeout: u64) -> Result<String> {
            let known = name.strip_prefix("appcmd:appinfo:").is_some_and(|id| self.packages.contains(&id));
            Ok(format!("\nappcmd_exitcode:{}\n", if known { 0 } else { 255 }))
        }
        fn has_root(&self) -> Result<bool> {
            Ok(false)
        }
        fn exists(&self, remote: &str) -> Result<bool> {
            Ok(self.paths.iter().any(|path| path == remote))
        }
        fn reachable(&self, _timeout: u64) -> bool {
            true
        }
    }

    #[test]
    fn the_state_without_root_comes_from_sdb() {
        let id = "org.example.app";
        let state = read_state(&SdbHost { paths: vec![], packages: vec![] }, id).unwrap();
        assert_eq!(state, TvState { sdb_only: true, ..TvState::default() });
        assert!(check_rules(&info(1), &state, 1).is_ok());

        let paths = vec![format!("{RUNTIME_ROOT}/build-id"), wrapper_apk(id)];
        let state = read_state(&SdbHost { paths, packages: vec![id] }, id).unwrap();
        assert_eq!((state.runtime.as_str(), state.present, state.wrapper), (UNKNOWN_VERSION, true, true));
        assert!(check_rules(&info(1), &state, 1).is_ok());
        let mut arm64 = info(1);
        arm64.abis = vec!["arm64-v8a".into()];
        assert!(check_rules(&arm64, &state, 1).is_err());

        let state = read_state(&SdbHost { paths: vec![], packages: vec![id] }, id).unwrap();
        assert!(check_rules(&info(1), &state, 1).unwrap_err().to_string().contains("Tizen app"));
    }

    #[test]
    fn only_a_missing_runtime_installs_without_a_question() {
        assert_eq!(runtime_step("", "0.2.0"), RuntimeStep::Install);
        assert_eq!(runtime_step("0.1.9", "0.2.0"), RuntimeStep::Offer);
        assert_eq!(runtime_step("0.2.0", "0.2.0"), RuntimeStep::Keep);
        assert_eq!(runtime_step("0.10.0", "0.2.0"), RuntimeStep::Keep);
        assert_eq!(runtime_step(UNKNOWN_VERSION, "0.2.0"), RuntimeStep::Keep);
    }

    #[test]
    fn one_tpk_is_necessary() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        assert!(single_tpk(std::slice::from_ref(&out), "x").is_err());
        fs::write(out.join("a.tpk"), "").unwrap();
        assert_eq!(single_tpk(std::slice::from_ref(&out), "x").unwrap(), out.join("a.tpk"));
        fs::write(out.join("b.tpk"), "").unwrap();
        assert!(single_tpk(&[out], "x").unwrap_err().to_string().contains("builds 2"));
    }

    #[test]
    fn applist_gives_the_app_ids() {
        let text = "\tApplication List for user 5001\n\t Name \t AppID \n\t=================================================\n\t'F-Droid'\t 'org.fdroid.fdroid'\n\t'SSH (Root)'\t 'io.github.tizenforge.sshd.root.ui'\n\t'bad id'\t 'not a valid id'\n";
        assert_eq!(parse_applist(text), ["org.fdroid.fdroid", "io.github.tizenforge.sshd.root.ui"]);
    }
}
