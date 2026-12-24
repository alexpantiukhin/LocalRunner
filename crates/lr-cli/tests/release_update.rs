mod common;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use common::TempDir;
use ed25519_dalek::{Signer, SigningKey};
use lr_cli::commands::plugin_update::Selection;
use lr_cli::commands::upgrade_cmd::parse_version;
use lr_cli::commands::upgrade_fetch::{
    fetch_and_relaunch, fetch_and_relaunch_with, is_installed, relaunch_args,
};
use lr_cli::commands::UpgradeArgs;
use lr_cli::paths::Layout;
use lr_cli::release::{
    asset_name, asset_url, fetch_release, from_offline, latest_version, Fetch, NAMESPACE,
};
use sha2::{Digest, Sha256, Sha512};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

struct MapFetch {
    files: HashMap<String, Vec<u8>>,
    asked: Mutex<Vec<String>>,
}

impl MapFetch {
    fn new(files: Vec<(String, Vec<u8>)>) -> MapFetch {
        MapFetch {
            files: files.into_iter().collect(),
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl Fetch for MapFetch {
    fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        self.asked.lock().unwrap().push(url.to_string());
        self.files
            .get(url)
            .cloned()
            .ok_or_else(|| format!("{url}: 404"))
    }
}

fn put(out: &mut Vec<u8>, field: &[u8]) {
    out.extend_from_slice(&(field.len() as u32).to_be_bytes());
    out.extend_from_slice(field);
}

fn key(seed: u8) -> (SigningKey, String) {
    let signing = SigningKey::from_bytes(&[seed; 32]);
    let mut blob = Vec::new();
    put(&mut blob, b"ssh-ed25519");
    put(&mut blob, signing.verifying_key().as_bytes());
    let line = format!("ssh-ed25519 {} test", STANDARD.encode(blob));
    (signing, line)
}

fn sign(signing: &SigningKey, namespace: &str, message: &[u8]) -> String {
    let mut data = b"SSHSIG".to_vec();
    put(&mut data, namespace.as_bytes());
    put(&mut data, b"");
    put(&mut data, b"sha512");
    put(&mut data, &Sha512::digest(message));
    let signature = signing.sign(&data).to_bytes();
    let mut public = Vec::new();
    put(&mut public, b"ssh-ed25519");
    put(&mut public, signing.verifying_key().as_bytes());
    let mut sig_blob = Vec::new();
    put(&mut sig_blob, b"ssh-ed25519");
    put(&mut sig_blob, &signature);
    let mut blob = b"SSHSIG".to_vec();
    blob.extend_from_slice(&1u32.to_be_bytes());
    put(&mut blob, &public);
    put(&mut blob, namespace.as_bytes());
    put(&mut blob, b"");
    put(&mut blob, b"sha512");
    put(&mut blob, &sig_blob);
    let body = STANDARD.encode(blob);
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(70)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN SSH SIGNATURE-----\n{}\n-----END SSH SIGNATURE-----\n",
        lines.join("\n")
    )
}

fn archive(binary: &[u8]) -> Vec<u8> {
    if cfg!(windows) {
        use std::io::Write;
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["localrunner.exe", "localrunnerw.exe"] {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(binary).unwrap();
        }
        zip.finish().unwrap().into_inner()
    } else {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(binary.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, "localrunner", binary).unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    }
}

fn sums_for(archive: &[u8]) -> String {
    let hash: String = Sha256::digest(archive)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{hash}  {}\n", asset_name())
}

struct Release {
    fetch: MapFetch,
    keys: Vec<String>,
}

fn release(version: &str, archive_bytes: Vec<u8>, sums: String, namespace: &str) -> Release {
    let (signing, line) = key(1);
    let sig = sign(&signing, namespace, sums.as_bytes());
    Release {
        fetch: MapFetch::new(vec![
            (asset_url(version, "SHA256SUMS"), sums.into_bytes()),
            (asset_url(version, "SHA256SUMS.sig"), sig.into_bytes()),
            (asset_url(version, asset_name()), archive_bytes),
        ]),
        keys: vec![line],
    }
}

fn good(version: &str) -> Release {
    let bytes = archive(b"new binary");
    let sums = sums_for(&bytes);
    release(version, bytes, sums, NAMESPACE)
}

fn entries(dir: &Path) -> usize {
    std::fs::read_dir(dir).unwrap().count()
}

#[test]
fn latest_version_skips_prereleases() {
    let body = r#"[
        {"tag_name": "v0.4.0-rc1", "prerelease": true, "draft": false},
        {"tag_name": "v0.4.0", "prerelease": false, "draft": true},
        {"tag_name": "v0.3.0", "prerelease": false, "draft": false},
        {"tag_name": "v0.2.0", "prerelease": false, "draft": false}
    ]"#;
    let fetch = MapFetch::new(vec![(
        "https://api.github.com/repos/alexpantiukhin/LocalRunner/releases".into(),
        body.as_bytes().to_vec(),
    )]);
    assert_eq!(latest_version(&fetch), Ok("0.3.0".to_string()));
    let none = MapFetch::new(vec![(
        "https://api.github.com/repos/alexpantiukhin/LocalRunner/releases".into(),
        b"[]".to_vec(),
    )]);
    assert!(latest_version(&none).is_err());
}

#[test]
fn a_verified_release_is_unpacked() {
    let dir = TempDir::new("release_ok");
    let r = good("0.3.0");
    let binary = fetch_release(&r.fetch, &r.keys, "0.3.0", dir.path()).unwrap();
    assert_eq!(std::fs::read(&binary).unwrap(), b"new binary");
}

#[test]
fn fetch_release_installs_nothing_on_a_bad_signature() {
    let dir = TempDir::new("release_bad_sig");
    let bytes = archive(b"new binary");
    let sums = sums_for(&bytes);
    let r = release("0.3.0", bytes, sums, "another-namespace");
    let err = fetch_release(&r.fetch, &r.keys, "0.3.0", dir.path()).unwrap_err();
    assert!(err.contains("not a release signature"), "{err}");
    assert_eq!(entries(dir.path()), 0);
    let (_, other) = key(2);
    let good = good("0.3.0");
    let err = fetch_release(&good.fetch, &[other], "0.3.0", dir.path()).unwrap_err();
    assert!(err.contains("does not trust"), "{err}");
    assert_eq!(entries(dir.path()), 0);
}

#[test]
fn fetch_release_installs_nothing_on_a_sha_mismatch() {
    let dir = TempDir::new("release_bad_sha");
    let signed_for = archive(b"what was signed");
    let sums = sums_for(&signed_for);
    let r = release("0.3.0", archive(b"what was served"), sums, NAMESPACE);
    let err = fetch_release(&r.fetch, &r.keys, "0.3.0", dir.path()).unwrap_err();
    assert!(err.contains("SHA-256"), "{err}");
    assert_eq!(entries(dir.path()), 0);
}

#[test]
fn a_truncated_archive_leaves_no_binary() {
    let dir = TempDir::new("release_truncated");
    let whole = archive(b"new binary");
    let cut = whole[..whole.len() / 2].to_vec();
    let sums = sums_for(&cut);
    let r = release("0.3.0", cut, sums, NAMESPACE);
    let err = fetch_release(&r.fetch, &r.keys, "0.3.0", dir.path()).unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(entries(dir.path()), 0);
}

#[test]
fn an_empty_key_list_refuses_with_no_release_key_built_in() {
    let dir = TempDir::new("release_no_keys");
    let r = good("0.3.0");
    let err = fetch_release(&r.fetch, &[], "0.3.0", dir.path()).unwrap_err();
    assert!(err.contains("no release key"), "{err}");
    assert!(
        r.fetch.asked.lock().unwrap().is_empty(),
        "nothing is downloaded"
    );
    let err = from_offline(&[], dir.path(), dir.path()).unwrap_err();
    assert!(err.contains("no release key"), "{err}");
}

#[test]
fn an_explicit_version_may_be_a_prerelease() {
    let dir = TempDir::new("release_pre");
    let r = good("0.4.0-rc1");
    assert!(fetch_release(&r.fetch, &r.keys, "0.4.0-rc1", dir.path()).is_ok());
    assert!(r.fetch.asked.lock().unwrap()[0].contains("/download/v0.4.0-rc1/"));
    for bad in ["", "latest", "1.2", "1.2.3/../x", "1.2.3 4"] {
        let err = fetch_release(&r.fetch, &r.keys, bad, dir.path()).unwrap_err();
        assert!(err.contains("not a version"), "{bad:?}: {err}");
    }
}

#[test]
fn offline_takes_the_three_files_from_a_directory() {
    let source = TempDir::new("offline_source");
    let r = good("0.3.0");
    for (url, bytes) in &r.fetch.files {
        let name = url.rsplit('/').next().unwrap();
        std::fs::write(source.path().join(name), bytes).unwrap();
    }
    let out = TempDir::new("offline_out");
    let binary = from_offline(&r.keys, source.path(), out.path()).unwrap();
    assert_eq!(std::fs::read(&binary).unwrap(), b"new binary");
    let out2 = TempDir::new("offline_out2");
    let archive_path = source.path().join(asset_name());
    assert!(from_offline(&r.keys, &archive_path, out2.path()).is_ok());
    std::fs::write(source.path().join("SHA256SUMS.sig"), "garbage").unwrap();
    let out3 = TempDir::new("offline_out3");
    assert!(from_offline(&r.keys, source.path(), out3.path()).is_err());
    assert_eq!(entries(out3.path()), 0);
}

fn upgrade_args() -> UpgradeArgs {
    UpgradeArgs {
        dir: None,
        yes: true,
        cancel: true,
        allow_elevated: false,
        dry_run: false,
        wait_timeout: None,
        version: Some("0.3.0".into()),
        offline: None,
        compose: Vec::new(),
        plugins: None,
        no_elevate: false,
    }
}

#[test]
fn the_downloaded_binary_keeps_no_elevate_before_the_subcommand() {
    let dir = TempDir::new("relaunch_no_elevate");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let mut args = upgrade_args();
    args.no_elevate = true;
    let argv = relaunch_args(&layout, &args);
    assert_eq!(&argv[4..6], ["--no-elevate", "upgrade"]);
}

#[test]
fn the_downloaded_binary_is_started_with_upgrade_and_the_remaining_flags() {
    let dir = TempDir::new("relaunch");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let r = good("0.3.0");
    let calls = Mutex::new(Vec::new());
    let spawn = |binary: &Path, argv: &[String]| {
        assert!(binary.is_file(), "the verified binary exists while it runs");
        calls.lock().unwrap().push(argv.to_vec());
        Ok(7)
    };
    let code = fetch_and_relaunch(&layout, &upgrade_args(), &r.fetch, &r.keys, &spawn);
    assert_eq!(code, Ok(7));
    let argv = calls.lock().unwrap()[0].clone();
    assert_eq!(argv[0], "--state-dir");
    assert_eq!(&argv[4..], ["upgrade", "--yes", "--cancel"]);
    let mut full = upgrade_args();
    full.wait_timeout = Some(std::time::Duration::from_secs(900));
    full.dry_run = true;
    full.plugins = Some(Selection::None);
    let tail = relaunch_args(&layout, &full);
    assert_eq!(
        &tail[4..],
        [
            "upgrade",
            "--yes",
            "--cancel",
            "--dry-run",
            "--plugins",
            "none",
            "--wait-timeout",
            "900s"
        ]
    );
}

#[derive(clap::Parser)]
struct Flags {
    #[command(flatten)]
    upgrade: UpgradeArgs,
}

#[test]
fn every_flag_of_upgrade_is_passed_on_to_the_downloaded_binary() {
    use clap::{CommandFactory, Parser};
    let dir = TempDir::new("relaunch_flags");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    for arg in Flags::command().get_arguments() {
        let Some(long) = arg.get_long() else { continue };
        if ["help", "version", "offline"].contains(&long) {
            continue;
        }
        let mut line = vec!["upgrade".to_string(), format!("--{long}")];
        if arg.get_action().takes_values() {
            line.push(match long {
                "dir" => "d".into(),
                "wait-timeout" => "90s".into(),
                "compose" => "c.yml".into(),
                "plugins" => "user,codex".into(),
                other => panic!("add a sample value for --{other}"),
            });
        }
        let argv = relaunch_args(&layout, &Flags::parse_from(&line).upgrade);
        assert!(
            argv.contains(&format!("--{long}")),
            "--{long} is not passed on: {argv:?}"
        );
    }
}

fn selection(text: &str) -> Option<Selection> {
    Some(Selection::parse(text).unwrap())
}

fn handover(version: &str, plugins: &str) -> (Result<i32, String>, Vec<Vec<String>>, usize) {
    let dir = TempDir::new("handover");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let r = good(version);
    let mut args = upgrade_args();
    args.version = Some(version.into());
    args.plugins = selection(plugins);
    let calls = Mutex::new(Vec::new());
    let spawn = |_: &Path, argv: &[String]| {
        calls.lock().unwrap().push(argv.to_vec());
        Ok(0)
    };
    let result = fetch_and_relaunch(&layout, &args, &r.fetch, &r.keys, &spawn);
    let asked = r.fetch.asked.lock().unwrap().len();
    (result, calls.into_inner().unwrap(), asked)
}

#[test]
fn a_release_without_the_plugins_flag_is_refused_when_its_default_differs() {
    for (version, plugins) in [
        ("0.20.0", "none"),
        ("0.20.0", "user"),
        ("0.20.0", "claude"),
        ("0.12.0", "all"),
    ] {
        let (result, calls, asked) = handover(version, plugins);
        let err = result.unwrap_err();
        assert!(
            err.contains("--plugins") && err.contains(version) && err.contains("0.21.0"),
            "{err}"
        );
        assert!(calls.is_empty(), "{version} {plugins}: {calls:?}");
        assert_eq!(asked, 0, "{version} {plugins}: nothing is downloaded");
    }
}

#[test]
fn a_release_without_the_plugins_flag_gets_no_flag_when_its_default_is_the_choice() {
    for (version, plugins) in [
        ("0.20.0", "all"),
        ("0.20.0", "claude,codex"),
        ("0.12.0", "none"),
    ] {
        let (result, calls, _) = handover(version, plugins);
        assert_eq!(result, Ok(0), "{version} {plugins}");
        assert!(
            !calls[0].iter().any(|a| a == "--plugins"),
            "{version} {plugins}: {calls:?}"
        );
    }
}

#[test]
fn the_first_release_with_the_plugins_flag_gets_it() {
    let (result, calls, _) = handover("0.21.0", "none");
    assert_eq!(result, Ok(0));
    assert!(
        calls[0].windows(2).any(|w| w == ["--plugins", "none"]),
        "{calls:?}"
    );
}

#[test]
fn the_version_of_an_offline_binary_decides_about_the_plugins_flag() {
    let source = TempDir::new("handover_offline_source");
    let dir = TempDir::new("handover_offline");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let r = good("0.20.0");
    for (url, bytes) in &r.fetch.files {
        let name = url.rsplit('/').next().unwrap();
        std::fs::write(source.path().join(name), bytes).unwrap();
    }
    let probe = |_: &Path| parse_version("localrunner 0.20.0");
    let mut args = upgrade_args();
    args.version = None;
    args.offline = Some(source.path().to_path_buf());
    let calls = Mutex::new(Vec::new());
    let spawn = |_: &Path, argv: &[String]| {
        calls.lock().unwrap().push(argv.to_vec());
        Ok(0)
    };
    args.plugins = selection("none");
    let result = fetch_and_relaunch_with(&layout, &args, &r.fetch, &r.keys, &probe, &spawn);
    assert!(result.unwrap_err().contains("0.20.0"));
    assert!(calls.lock().unwrap().is_empty());
    args.plugins = selection("all");
    let result = fetch_and_relaunch_with(&layout, &args, &r.fetch, &r.keys, &probe, &spawn);
    assert_eq!(result, Ok(0));
    assert!(!calls.lock().unwrap()[0].iter().any(|a| a == "--plugins"));
}

#[test]
fn an_offline_binary_without_a_readable_version_is_refused_with_the_plugins_flag() {
    let source = TempDir::new("handover_unread_source");
    let dir = TempDir::new("handover_unread");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let r = good("0.30.0");
    for (url, bytes) in &r.fetch.files {
        let name = url.rsplit('/').next().unwrap();
        std::fs::write(source.path().join(name), bytes).unwrap();
    }
    let probe = |_: &Path| None;
    let mut args = upgrade_args();
    args.version = None;
    args.offline = Some(source.path().to_path_buf());
    let calls = Mutex::new(Vec::new());
    let spawn = |_: &Path, argv: &[String]| {
        calls.lock().unwrap().push(argv.to_vec());
        Ok(0)
    };
    args.plugins = selection("none");
    let result = fetch_and_relaunch_with(&layout, &args, &r.fetch, &r.keys, &probe, &spawn);
    let err = result.unwrap_err();
    assert!(
        err.contains("version")
            && err.contains("cannot be read")
            && err.contains("run without `--plugins`"),
        "{err}"
    );
    assert!(calls.lock().unwrap().is_empty(), "nothing is started");
    args.plugins = None;
    let result = fetch_and_relaunch_with(&layout, &args, &r.fetch, &r.keys, &probe, &spawn);
    assert_eq!(
        result,
        Ok(0),
        "without the flag the version does not matter"
    );
}

#[test]
fn the_installed_version_is_not_downloaded_again() {
    let dir = TempDir::new("relaunch_same");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let same = MapFetch::new(Vec::new());
    let mut args = upgrade_args();
    args.version = Some(format!("v{}", env!("CARGO_PKG_VERSION")));
    let calls = Mutex::new(Vec::new());
    let spawn = |binary: &Path, argv: &[String]| {
        assert!(
            binary.is_file(),
            "a copy of this binary stands for the release"
        );
        calls.lock().unwrap().push(argv.to_vec());
        Ok(0)
    };
    let code = fetch_and_relaunch(&layout, &args, &same, &[], &spawn);
    assert_eq!(code, Ok(0));
    assert!(
        same.asked.lock().unwrap().is_empty(),
        "nothing is downloaded"
    );
    assert_eq!(calls.lock().unwrap().len(), 1, "the rest still runs");
}

#[test]
fn nothing_is_started_when_the_release_does_not_verify() {
    let dir = TempDir::new("relaunch_bad");
    let layout = Layout::new(dir.path().join("state"), dir.path().join("config"));
    let r = good("0.3.0");
    let (_, other) = key(2);
    let started = Mutex::new(false);
    let spawn = |_: &Path, _: &[String]| {
        *started.lock().unwrap() = true;
        Ok(0)
    };
    let code = fetch_and_relaunch(&layout, &upgrade_args(), &r.fetch, &[other], &spawn);
    assert!(code.is_err());
    assert!(!*started.lock().unwrap());
}

#[test]
fn running_from_another_folder_keeps_today_s_flow() {
    let dir = TempDir::new("installed");
    let installed = dir.path().join("localrunner");
    let other = dir.path().join("new-localrunner");
    std::fs::write(&installed, "a").unwrap();
    std::fs::write(&other, "b").unwrap();
    assert!(is_installed(&installed, &installed));
    assert!(!is_installed(&other, &installed));
    assert!(!is_installed(&dir.path().join("missing"), &installed));
}

#[test]
fn only_the_process_that_replaced_the_binaries_offers_the_service_update() {
    use lr_cli::commands::upgrade_cmd::offers_service_update;
    assert!(offers_service_update(false, false, true));
    assert!(!offers_service_update(true, false, true));
    assert!(!offers_service_update(false, true, true));
    assert!(!offers_service_update(false, false, false));
}

#[test]
fn a_service_older_than_the_binary_ends_the_upgrade_with_a_warning_that_names_the_command() {
    use lr_cli::commands::upgrade_cmd::service_warning;
    let text = service_warning(
        Some("0.11.0"),
        "0.12.0",
        "sudo localrunner broker update-service",
    )
    .unwrap();
    assert!(text.starts_with("warn  broker service: 0.11.0"), "{text}");
    assert!(text.contains("the binary is 0.12.0"), "{text}");
    assert!(
        text.contains("sudo localrunner broker update-service"),
        "{text}"
    );
    assert!(
        text.contains("update it: localrunner broker update-service"),
        "the short command comes first: {text}"
    );
    let unknown = service_warning(None, "0.12.0", "cmd").unwrap();
    assert!(unknown.contains("version unknown"), "{unknown}");
    assert!(service_warning(Some("0.12.0"), "0.12.0", "cmd").is_none());
}

#[test]
fn a_service_that_stays_old_gives_exit_code_2_and_failures_keep_their_codes() {
    use lr_cli::commands::upgrade_cmd::exit_with_service;
    assert_eq!(exit_with_service(0, 0, false), 0);
    assert_eq!(exit_with_service(0, 0, true), 2);
    assert_eq!(exit_with_service(1, 0, true), 1);
    assert_eq!(
        exit_with_service(0, 1, true),
        2,
        "a refused or failed elevation leaves the service old: exit 2"
    );
    assert_eq!(exit_with_service(0, 1, false), 1);
}

#[test]
fn the_offer_to_update_the_service_is_made_also_when_the_upgrade_ended_with_a_warning() {
    use lr_cli::commands::upgrade_cmd::offers_service_update_after;
    assert!(offers_service_update_after(&Ok(0)));
    assert!(offers_service_update_after(&Ok(1)));
    assert!(!offers_service_update_after(&Err("refused".to_string())));
}

#[test]
fn a_403_or_429_from_the_github_api_names_the_rate_limit_and_the_way_around_it() {
    use lr_cli::release::status_error;
    let url = "https://api.github.com/repos/x/y/releases";
    let headers = |name: &str| match name {
        "x-ratelimit-reset" => Some("1700003600".to_string()),
        _ => None,
    };
    let text = status_error(url, 403, headers, 1_700_000_000);
    assert!(text.contains("status code 403"), "{text}");
    assert!(text.contains("rate limit"), "{text}");
    assert!(text.contains("resets in about 60 min"), "{text}");
    assert!(
        text.contains("--version X.Y.Z") && text.contains("--offline"),
        "{text}"
    );
    let retry = |name: &str| (name == "retry-after").then(|| "90".to_string());
    assert!(status_error(url, 429, retry, 0).contains("resets in about 2 min"));
    let bare = status_error(url, 403, |_| None, 0);
    assert!(
        bare.contains("rate limit") && !bare.contains("resets in"),
        "{bare}"
    );
    assert_eq!(
        status_error(url, 404, |_| None, 0),
        "https://api.github.com/repos/x/y/releases: status code 404"
    );
}

mod resuming_download {
    use lr_cli::release::{download_resuming, Opened};
    use std::io::{Cursor, Read};

    struct CutAfter {
        data: Cursor<Vec<u8>>,
        left: usize,
    }

    impl Read for CutAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let more = (self.data.position() as usize) < self.data.get_ref().len();
            if self.left == 0 && more {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "connection reset",
                ));
            }
            let room = buf.len().min(self.left);
            let n = self.data.read(&mut buf[..room])?;
            self.left -= n;
            Ok(n)
        }
    }

    fn body() -> Vec<u8> {
        (0..200_000u32).map(|i| (i % 251) as u8).collect()
    }

    #[test]
    fn a_cut_connection_continues_from_the_bytes_already_held() {
        let whole = body();
        let mut asked = Vec::new();
        let got = download_resuming(
            "https://example.test/a.tar.gz",
            5,
            |from| {
                asked.push(from);
                let rest = whole[from as usize..].to_vec();
                let cut = if from == 0 { 70_000 } else { usize::MAX };
                Ok(Opened {
                    length: Some(rest.len() as u64),
                    reader: Box::new(CutAfter {
                        data: Cursor::new(rest),
                        left: cut,
                    }),
                    resumed: from > 0,
                })
            },
            &mut |_, _| {},
        )
        .expect("the download finishes");
        assert_eq!(got, whole);
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked[1] > 0 && asked[1] <= 70_000, "{asked:?}");
    }

    #[test]
    fn a_server_that_ignores_the_range_restarts_the_download() {
        let whole = body();
        let mut opened = 0;
        let got = download_resuming(
            "https://example.test/a.tar.gz",
            5,
            |_| {
                opened += 1;
                let cut = if opened == 1 { 50_000 } else { usize::MAX };
                Ok(Opened {
                    length: Some(whole.len() as u64),
                    reader: Box::new(CutAfter {
                        data: Cursor::new(whole.clone()),
                        left: cut,
                    }),
                    resumed: false,
                })
            },
            &mut |_, _| {},
        )
        .expect("the download finishes");
        assert_eq!(got, whole);
    }

    #[test]
    fn a_link_that_keeps_failing_ends_with_the_offline_way_out() {
        let err = download_resuming(
            "https://example.test/a.tar.gz",
            2,
            |_| {
                Ok(Opened {
                    length: Some(10),
                    reader: Box::new(CutAfter {
                        data: Cursor::new(vec![1; 10]),
                        left: 0,
                    }),
                    resumed: false,
                })
            },
            &mut |_, _| {},
        )
        .expect_err("it never gets the body");
        assert!(err.contains("upgrade --offline ARCHIVE"), "{err}");
        assert!(err.contains("gh release download"), "{err}");
    }
}
