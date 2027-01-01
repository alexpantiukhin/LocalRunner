//! The files `unmanaged add` writes for a GitHub Actions runner: two hook scripts that call this
//! binary, and the two lines of the runner's `.env` that point the runner at them.

use crate::os_service::Os;
use std::io;
use std::path::{Path, PathBuf};

/// The `.env` variable of the script the runner runs before a job.
pub const JOB_STARTED_VAR: &str = "ACTIONS_RUNNER_HOOK_JOB_STARTED";
/// The `.env` variable of the script the runner runs after a job.
pub const JOB_COMPLETED_VAR: &str = "ACTIONS_RUNNER_HOOK_JOB_COMPLETED";

const MARKER: &str = "# localrunner unmanaged hook ";

/// The files of one registration under the runner directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookFiles {
    /// The script that takes the slot before a job.
    pub started: PathBuf,
    /// The script that gives the slot back after a job.
    pub completed: PathBuf,
    /// The file the hooks append the reason of a failure to.
    pub log: PathBuf,
}

/// What a write or a removal did to the `.env` file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvChange {
    /// The file already said what it should.
    Unchanged,
    /// The file was written or changed.
    Changed,
}

impl HookFiles {
    /// The paths of the hook files of `dir` for `os`.
    pub fn of(os: Os, dir: &Path) -> HookFiles {
        let ext = if os == Os::Windows { "ps1" } else { "sh" };
        let hooks = dir.join("hooks");
        HookFiles {
            started: hooks.join(format!("job-started.{ext}")),
            completed: hooks.join(format!("job-completed.{ext}")),
            log: dir.join("localrunner-hook.log"),
        }
    }
}

/// `text` as one word of a command line of `os`: single-quoted for sh or PowerShell.
pub fn quote(os: Os, text: &str) -> String {
    if os == Os::Windows {
        ps_quote(text)
    } else {
        sh_quote(text)
    }
}

fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn ps_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// How long the `job-started` hook waits for the slot when `unmanaged add` was given no
/// `--max-wait`: a wait counts against the `timeout-minutes` of the GitHub job, so it has a
/// bound; the job limit needs a margin above it.
pub const DEFAULT_MAX_WAIT: std::time::Duration = std::time::Duration::from_secs(3600);

/// The state and configuration directories the hooks are told to use: the global flags the
/// registration was made with, so that the hooks talk to the broker it was registered in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookFlags {
    /// `--state-dir` of the registration.
    pub state_dir: Option<PathBuf>,
    /// `--config-dir` of the registration.
    pub config_dir: Option<PathBuf>,
    /// `--max-wait` of the acquire hook (`job-started`); none, the hook is written with
    /// [`DEFAULT_MAX_WAIT`].
    pub max_wait: Option<std::time::Duration>,
}

impl HookFlags {
    /// The flags hooks of the installation `layout` need: the directories that are not the ones a
    /// command without flags uses (`default_root` and, for the configuration, the state directory).
    pub fn of_layout(layout: &crate::paths::Layout, default_root: Option<&Path>) -> HookFlags {
        HookFlags {
            state_dir: (default_root != Some(layout.root.as_path())).then(|| layout.root.clone()),
            config_dir: (layout.config != layout.root).then(|| layout.config.clone()),
            max_wait: None,
        }
    }

    /// The flags of an `unmanaged add`: the flags it was given and, when no `--state-dir` was
    /// given but `env_state` (LOCALRUNNER_STATE_DIR) made the state directory, that resolved
    /// directory too, since the environment of the Actions runner is not this one; not when it is
    /// `default_root`, which the hooks use anyway.
    pub fn resolved(
        layout: &crate::paths::Layout,
        state_flag: Option<PathBuf>,
        config_flag: Option<PathBuf>,
        env_state: Option<&std::ffi::OsStr>,
        default_root: Option<&Path>,
    ) -> HookFlags {
        let from_env =
            env_state.is_some_and(|v| !v.is_empty()) && default_root != Some(layout.root.as_path());
        HookFlags {
            state_dir: state_flag.or_else(|| from_env.then(|| layout.root.clone())),
            config_dir: config_flag,
            max_wait: None,
        }
    }

    /// The flags as words of a command line of `os`, each with a leading space and its path
    /// quoted the way the hook scripts quote it; empty when none is set.
    pub fn quoted(&self, os: Os) -> String {
        self.words(if os == Os::Windows {
            ps_quote
        } else {
            sh_quote
        })
    }

    fn words(&self, quote: fn(&str) -> String) -> String {
        [
            ("--state-dir", &self.state_dir),
            ("--config-dir", &self.config_dir),
        ]
        .iter()
        .filter_map(|(flag, dir)| {
            dir.as_ref()
                .map(|d| format!(" {flag} {}", quote(&d.display().to_string())))
        })
        .collect()
    }
}

fn script(os: Os, exe: &Path, flags: &HookFlags, verb: &str, name: &str, log: &Path) -> String {
    let text = script_as_given(os, exe, &with_wait(flags), verb, name, log);
    guarded(os, exe, name, log, text)
}

fn guarded(os: Os, exe: &Path, name: &str, log: &Path, text: String) -> String {
    let marker = format!("{MARKER}{name}{}", eol(os));
    text.replacen(&marker, &format!("{marker}{}", guard(os, exe, log)), 1)
}

fn with_wait(flags: &HookFlags) -> HookFlags {
    HookFlags {
        max_wait: flags.max_wait.or(Some(DEFAULT_MAX_WAIT)),
        ..flags.clone()
    }
}

fn eol(os: Os) -> &'static str {
    match os {
        Os::Windows => "\r\n",
        _ => "\n",
    }
}

fn guard(os: Os, exe: &Path, log: &Path) -> String {
    let (exe, log) = (exe.display().to_string(), log.display().to_string());
    let said = quote(
        os,
        &format!("localrunner: {exe} is not there; the job goes on without a slot"),
    );
    let (exe, log) = (quote(os, &exe), quote(os, &log));
    match os {
        Os::Windows => format!(
            "if (-not (Test-Path -LiteralPath {exe})) {{ Write-Output {said}; Add-Content -LiteralPath {log} -Value {said} -ErrorAction SilentlyContinue; exit 0 }}\r\n"
        ),
        _ => format!("[ -e {exe} ] || {{ echo {said} | tee -a {log}; exit 0; }}\n"),
    }
}

fn stub(os: Os, name: &str) -> String {
    let eol = eol(os);
    let first = match os {
        Os::Windows => "",
        _ => "#!/bin/sh\n",
    };
    format!("{first}{MARKER}{name}{eol}exit 0{eol}")
}

fn script_as_given(
    os: Os,
    exe: &Path,
    flags: &HookFlags,
    verb: &str,
    name: &str,
    log: &Path,
) -> String {
    let (exe, log, name) = (exe.display().to_string(), log.display().to_string(), name);
    let wait = match (verb, flags.max_wait) {
        ("acquire", Some(w)) => format!(" --max-wait {}s", w.as_secs()),
        _ => String::new(),
    };
    if os == Os::Windows {
        format!(
            "{MARKER}{name}\r\n& {}{} slot {verb} {}{wait} --log {}\r\nexit $LASTEXITCODE\r\n",
            ps_quote(&exe),
            flags.words(ps_quote),
            ps_quote(name),
            ps_quote(&log)
        )
    } else {
        format!(
            "#!/bin/sh\n{MARKER}{name}\n{}{} slot {verb} {}{wait} --log {}\nexit $?\n",
            sh_quote(&exe),
            flags.words(sh_quote),
            sh_quote(name),
            sh_quote(&log)
        )
    }
}

fn put(path: &Path, text: &str, executable: bool) -> io::Result<()> {
    crate::config_edit::replace_text(path, text, |temp| match executable {
        true => make_executable(temp),
        false => Ok(()),
    })
    .map_err(io::Error::other)
}

#[cfg(unix)]
fn make_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Writes `<dir>/hooks/job-started` and `job-completed` (`.sh` or `.ps1`): each runs `exe slot
/// acquire|release <name> --log <dir>/localrunner-hook.log` and ends with the exit code of that
/// command; the first lines are a marker naming runner `name`. A file that exists without the
/// marker is not overwritten (see [`check_hooks`]). Writing twice leaves the same files. A script
/// is replaced as a whole, so a hook that waits for its slot meanwhile ends as it began.
pub fn write_hooks(os: Os, dir: &Path, exe: &Path, name: &str) -> io::Result<HookFiles> {
    write_hooks_with(os, dir, exe, name, &HookFlags::default())
}

/// [`write_hooks`] with `flags` placed before `slot` in the commands of the scripts; none given,
/// the scripts are as `write_hooks` writes them.
pub fn write_hooks_with(
    os: Os,
    dir: &Path,
    exe: &Path,
    name: &str,
    flags: &HookFlags,
) -> io::Result<HookFiles> {
    check_hooks(os, dir, name)?;
    let files = HookFiles::of(os, dir);
    if let Some(parent) = files.started.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let unix = os != Os::Windows;
    for (path, text) in hook_texts(os, dir, exe, name, flags) {
        put(&path, &text, unix)?;
    }
    Ok(files)
}

/// The two scripts [`write_hooks_with`] writes, each with its path: `job-started`, then
/// `job-completed`.
pub fn hook_texts(
    os: Os,
    dir: &Path,
    exe: &Path,
    name: &str,
    flags: &HookFlags,
) -> [(PathBuf, String); 2] {
    let files = HookFiles::of(os, dir);
    let started = script(os, exe, flags, "acquire", name, &files.log);
    let completed = script(os, exe, flags, "release", name, &files.log);
    [(files.started, started), (files.completed, completed)]
}

/// How the hook scripts of a registration compare with what this version writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HookState {
    /// Both are what this version writes.
    Current,
    /// These were generated by another version: the path and the text this version writes.
    Outdated(Vec<(PathBuf, String)>),
    /// They call this other binary.
    OtherBinary(PathBuf),
    /// These are not there.
    Missing(Vec<PathBuf>),
    /// A file is not a script localrunner generated for this runner; which one and why.
    NotGenerated(String),
    /// A file cannot be read; which one and why.
    Unreadable(String),
}

/// What [`review_hooks`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookReview {
    /// How the scripts compare.
    pub state: HookState,
    /// The settings the scripts carry; the given ones where they tell none, and always a
    /// `max_wait`.
    pub settings: HookFlags,
}

struct Generated {
    exe: PathBuf,
    flags: HookFlags,
}

fn words(os: Os, line: &str) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' => out.extend(word.take()),
            '\'' => {
                let word = word.get_or_insert_with(String::new);
                loop {
                    match chars.next()? {
                        '\'' if os == Os::Windows && chars.peek() == Some(&'\'') => {
                            chars.next();
                            word.push('\'');
                        }
                        '\'' => break,
                        c => word.push(c),
                    }
                }
            }
            '\\' if os != Os::Windows => {
                word.get_or_insert_with(String::new).push(chars.next()?);
            }
            c if c.is_ascii_alphanumeric() || "-_./:".contains(c) => {
                word.get_or_insert_with(String::new).push(c);
            }
            _ => return None,
        }
    }
    out.extend(word);
    Some(out)
}

fn generated(os: Os, verb: &str, name: &str, text: &str) -> Option<Generated> {
    let mut lines = text.lines();
    if os != Os::Windows && lines.next()? != "#!/bin/sh" {
        return None;
    }
    if lines.next()?.strip_prefix(MARKER)? != name {
        return None;
    }
    let mut call = lines.next()?;
    let guarded = match os == Os::Windows {
        true => "if (-not (Test-Path ",
        false => "[ -e ",
    };
    if call.starts_with(guarded) {
        call = lines.next()?;
    }
    let (call, end) = match os == Os::Windows {
        true => (call.strip_prefix("& ")?, "exit $LASTEXITCODE"),
        false => (call, "exit $?"),
    };
    if lines.next()? != end || lines.next().is_some() {
        return None;
    }
    let mut words = words(os, call)?.into_iter();
    let exe = PathBuf::from(words.next()?);
    let mut flags = HookFlags::default();
    loop {
        match words.next()?.as_str() {
            "--state-dir" => flags.state_dir = Some(words.next()?.into()),
            "--config-dir" => flags.config_dir = Some(words.next()?.into()),
            "slot" => break,
            _ => return None,
        }
    }
    if words.next()? != verb || words.next()? != name {
        return None;
    }
    while let Some(flag) = words.next() {
        let value = words.next()?;
        match flag.as_str() {
            "--max-wait" if verb == "acquire" => {
                flags.max_wait = Some(crate::commands::upgrade_cmd::parse_duration(&value).ok()?);
            }
            "--log" => {}
            _ => return None,
        }
    }
    Some(Generated { exe, flags })
}

/// The binaries the hook scripts of runner `name` in `dir`, read through `read`, call, each once; a
/// script that is not there or was not generated for this runner names none. Why a script cannot be
/// read as an error.
pub fn hook_binaries(
    os: Os,
    dir: &Path,
    name: &str,
    read: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> Result<Vec<PathBuf>, String> {
    let files = HookFiles::of(os, dir);
    let mut out = Vec::new();
    for (path, verb) in [(files.started, "acquire"), (files.completed, "release")] {
        let bytes = match read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(with_path(&path, e).to_string()),
        };
        let text = String::from_utf8(bytes).unwrap_or_default();
        if let Some(found) = generated(os, verb, name, &text) {
            if !out.contains(&found.exe) {
                out.push(found.exe);
            }
        }
    }
    Ok(out)
}

/// Whether `a` and `b` are the same file: compared resolved where both exist, else by name.
pub fn same_binary(os: Os, a: &Path, b: &Path) -> bool {
    if let (Ok(a), Ok(b)) = (a.canonicalize(), b.canonicalize()) {
        return a == b;
    }
    match os == Os::Windows {
        true => {
            let text = |p: &Path| p.to_string_lossy().replace('/', "\\").to_lowercase();
            text(a) == text(b)
        }
        false => a == b,
    }
}

/// Compares the hook scripts of runner `name` in `dir`, read through `read`, with what this
/// version writes for the binary `exe` and the settings each script carries. Only a script that is
/// byte for byte what this version or an earlier one writes counts as generated. `given` are the
/// settings reported when the scripts tell none.
pub fn review_hooks(
    os: Os,
    dir: &Path,
    exe: &Path,
    name: &str,
    given: &HookFlags,
    read: &dyn Fn(&Path) -> io::Result<Vec<u8>>,
) -> HookReview {
    let files = HookFiles::of(os, dir);
    let mut settings: Option<HookFlags> = None;
    let (mut unreadable, mut foreign, mut other) = (None, None, None);
    let (mut missing, mut outdated) = (Vec::new(), Vec::new());
    for (path, verb) in [(files.started, "acquire"), (files.completed, "release")] {
        let bytes = match read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                missing.push(path);
                continue;
            }
            Err(e) => {
                unreadable.get_or_insert(format!("{}: {e}", path.display()));
                continue;
            }
        };
        let text = String::from_utf8(bytes).unwrap_or_default();
        if text == stub(os, name) {
            missing.push(path);
            continue;
        }
        let found = generated(os, verb, name, &text);
        if let Some(found) = &found {
            settings.get_or_insert(found.flags.clone());
        }
        let known = found.and_then(|Generated { exe, flags }| {
            let current = script(os, &exe, &flags, verb, name, &files.log);
            let earlier = [flags.clone(), with_wait(&flags)]
                .map(|f| script_as_given(os, &exe, &f, verb, name, &files.log));
            let unbounded = guarded(os, &exe, name, &files.log, earlier[0].clone());
            (text == current || text == unbounded || earlier.contains(&text))
                .then_some((exe, current))
        });
        let Some((called, current)) = known else {
            foreign.get_or_insert(format!(
                "{} is not a hook localrunner generated for {name}, or it was edited",
                path.display()
            ));
            continue;
        };
        if !same_binary(os, &called, exe) {
            other.get_or_insert(called);
        } else if text != current {
            outdated.push((path, current));
        }
    }
    let state = if let Some(why) = unreadable {
        HookState::Unreadable(why)
    } else if let Some(why) = foreign {
        HookState::NotGenerated(why)
    } else if !missing.is_empty() {
        HookState::Missing(missing)
    } else if let Some(exe) = other {
        HookState::OtherBinary(exe)
    } else if !outdated.is_empty() {
        HookState::Outdated(outdated)
    } else {
        HookState::Current
    };
    let mut settings = settings.unwrap_or_else(|| given.clone());
    settings.max_wait.get_or_insert(DEFAULT_MAX_WAIT);
    HookReview { state, settings }
}

/// Writes the scripts of [`HookState::Outdated`]; the first failure stops it and names the file.
pub fn rewrite_hooks(os: Os, outdated: &[(PathBuf, String)]) -> io::Result<()> {
    for (path, text) in outdated {
        put(path, text, os != Os::Windows).map_err(|e| with_path(path, e))?;
    }
    Ok(())
}

pub(crate) fn word(os: Os, text: &str) -> String {
    let plain = |c: char| {
        c.is_ascii_alphanumeric() || "-_./:".contains(c) || (c == '\\' && os == Os::Windows)
    };
    match !text.is_empty() && text.chars().all(plain) {
        true => text.to_string(),
        false => quote(os, text),
    }
}

/// The account of the owner of hook files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Account {
    /// The login name.
    Name(String),
    /// The uid of an owner that has no passwd entry.
    Uid(u32),
    /// An owner that cannot be told, since this user cannot read the directory.
    Unknown,
}

impl From<&str> for Account {
    fn from(name: &str) -> Account {
        Account::Name(name.to_string())
    }
}

/// The OS user, other than the one of this process, that owns the hook files of a runner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherOwner {
    /// Who it is.
    pub account: Account,
    /// The user's own copy of `localrunner`, when the user cannot run the current one.
    pub copy: Option<PathBuf>,
}

/// The whole `unmanaged add` command that writes the hooks of registration `name` again and
/// keeps its settings; the broker keeps the label by itself.
pub fn add_command(
    os: Os,
    exe: &Path,
    name: &str,
    dir: &str,
    ttl_s: u64,
    flags: &HookFlags,
    other: Option<&OtherOwner>,
) -> String {
    let program = other.and_then(|o| o.copy.as_deref()).unwrap_or(exe);
    let program = word(os, &program.display().to_string());
    let call = if program.starts_with('\'') && os == Os::Windows {
        "& "
    } else {
        ""
    };
    let sudo = match other.map(|o| &o.account) {
        Some(Account::Name(user)) => format!("sudo -u {} -H ", word(os, user)),
        _ => String::new(),
    };
    format!(
        "{sudo}{call}{program}{}",
        add_arguments(os, name, dir, ttl_s, flags)
    )
}

fn add_arguments(os: Os, name: &str, dir: &str, ttl_s: u64, flags: &HookFlags) -> String {
    format!(
        "{} unmanaged add {} --kind actions --dir {} --ttl {ttl_s}s --max-wait {}s",
        flags.quoted(os),
        word(os, name),
        word(os, dir),
        flags.max_wait.unwrap_or(DEFAULT_MAX_WAIT).as_secs()
    )
}

/// What to do to write the hooks of registration `name` again: [`add_command`], preceded by the
/// copy to update first when the owner of the files cannot run `exe`. For an owner without an
/// account only the arguments are given, so that nothing is run as the current user.
pub fn add_advice(
    os: Os,
    exe: &Path,
    name: &str,
    dir: &str,
    ttl_s: u64,
    flags: &HookFlags,
    other: Option<&OtherOwner>,
) -> String {
    if let Some(Account::Unknown) = other.map(|o| &o.account) {
        return format!(
            "run it as the OS user that owns {dir}, with a copy of localrunner that user can run and these arguments: {}",
            add_arguments(os, name, dir, ttl_s, flags).trim_start()
        );
    }
    if let Some(Account::Uid(uid)) = other.map(|o| &o.account) {
        return format!(
            "run it as the owner of the files (uid {uid}, which has no passwd entry), with a copy of localrunner that user can run and these arguments: {}",
            add_arguments(os, name, dir, ttl_s, flags).trim_start()
        );
    }
    let command = add_command(os, exe, name, dir, ttl_s, flags, other);
    let named = other.and_then(|o| match (&o.account, &o.copy) {
        (Account::Name(user), Some(copy)) => Some((user, copy)),
        _ => None,
    });
    match named {
        Some((user, copy)) => format!(
            "first update {}, the copy of {user}, which may be unable to run {}, then run: {command}",
            copy.display(),
            exe.display()
        ),
        None => format!("run: {command}"),
    }
}

/// What the file system says about one component of the path to a binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    /// The uid that owns it.
    pub owner: u32,
    /// Its permission bits.
    pub mode: u32,
    /// Whether it carries an access control list beside the mode bits.
    pub acl: bool,
}

/// Whether the user `uid` can certainly run the binary whose path has the components `path`
/// (the file and every directory above it). The groups of the user are not looked up, so a
/// file of another user needs both the group and the other execute bit, and no list.
pub fn certainly_runs(uid: u32, path: &[Access]) -> bool {
    path.iter().all(|a| {
        let needed = if a.owner == uid { 0o100 } else { 0o011 };
        !a.acl && a.mode & needed == needed
    })
}

#[cfg(target_os = "linux")]
fn has_access_list(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return true;
    };
    let name = b"system.posix_acl_access\0";
    let size =
        unsafe { libc::getxattr(path.as_ptr(), name.as_ptr().cast(), std::ptr::null_mut(), 0) };
    size >= 0
}

#[cfg(all(unix, not(target_os = "linux")))]
fn has_access_list(_path: &Path) -> bool {
    false
}

/// Whether the user `uid` can certainly run the binary at `exe`, by the file and every directory
/// above it. `true` on Windows.
#[cfg(unix)]
pub fn user_runs(uid: u32, exe: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let chain: Option<Vec<Access>> = exe
        .ancestors()
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| {
            let m = std::fs::metadata(path).ok()?;
            Some(Access {
                owner: m.uid(),
                mode: m.mode(),
                acl: has_access_list(path),
            })
        })
        .collect();
    chain.is_some_and(|chain| certainly_runs(uid, &chain))
}

/// Whether the user `uid` can certainly run the binary at `exe`, by the file and every directory
/// above it. `true` on Windows.
#[cfg(not(unix))]
pub fn user_runs(_uid: u32, _exe: &Path) -> bool {
    true
}

/// The user, other than the one of this process, that owns the hook files of the runner
/// directory `dir`, with their own copy of `localrunner` unless they certainly run `exe`: the one the
/// hooks call (`hooks_exe`), else the one in their home. `None` on Windows.
#[cfg(unix)]
pub fn other_owner(dir: &Path, exe: &Path, hooks_exe: Option<&Path>) -> Option<OtherOwner> {
    use std::os::unix::fs::MetadataExt;
    let script = HookFiles::of(Os::current(), dir).started;
    let uid = match std::fs::metadata(script).or_else(|_| std::fs::metadata(dir)) {
        Ok(found) => found.uid(),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            return Some(unreadable_owner(dir, exe, hooks_exe))
        }
        Err(_) => return None,
    };
    if uid == unsafe { libc::geteuid() } {
        return None;
    }
    let account = lr_net::account_of_uid(uid);
    let runs = user_runs(uid, exe);
    Some(hook_owner(uid, account, exe, runs, hooks_exe))
}

#[cfg(unix)]
fn unreadable_owner(dir: &Path, exe: &Path, hooks_exe: Option<&Path>) -> OtherOwner {
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::geteuid() };
    let above = dir
        .ancestors()
        .skip(1)
        .find_map(|path| std::fs::metadata(path).ok())
        .map(|found| found.uid())
        .filter(|uid| *uid != 0 && *uid != me);
    match above {
        Some(uid) => hook_owner(uid, lr_net::account_of_uid(uid), exe, false, hooks_exe),
        None => OtherOwner {
            account: Account::Unknown,
            copy: None,
        },
    }
}

/// The owner `uid` of hook files, from its passwd entry `account` (login name and home) and from
/// whether it certainly runs `exe` (`runs`).
pub fn hook_owner(
    uid: u32,
    account: Option<(String, PathBuf)>,
    exe: &Path,
    runs: bool,
    hooks_exe: Option<&Path>,
) -> OtherOwner {
    let Some((user, home)) = account else {
        return OtherOwner {
            account: Account::Uid(uid),
            copy: None,
        };
    };
    let copy = (!runs).then(|| {
        hooks_exe
            .filter(|h| *h != exe)
            .map_or_else(|| home.join(".local/bin/localrunner"), Path::to_path_buf)
    });
    OtherOwner {
        account: Account::Name(user),
        copy,
    }
}

/// The user, other than the one of this process, that owns the hook files of the runner
/// directory `dir`; `None` on Windows.
#[cfg(not(unix))]
pub fn other_owner(_dir: &Path, _exe: &Path, _hooks_exe: Option<&Path>) -> Option<OtherOwner> {
    None
}

fn key_of(line: &[u8]) -> &[u8] {
    let key = line.split(|b| *b == b'=').next().unwrap_or_default();
    if key.len() == line.len() {
        return &[];
    }
    key.trim_ascii()
}

fn our_var(line: &[u8]) -> Option<usize> {
    let key = key_of(line);
    [JOB_STARTED_VAR, JOB_COMPLETED_VAR]
        .iter()
        .position(|var| var.as_bytes() == key)
}

fn body(segment: &[u8]) -> (&[u8], &[u8]) {
    let end = segment.len();
    let cut = if segment.ends_with(b"\r\n") {
        end - 2
    } else if segment.ends_with(b"\n") {
        end - 1
    } else {
        end
    };
    segment.split_at(cut)
}

fn read_env(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Sets the two hook variables in `<dir>/.env` and keeps every other byte: a line of either
/// name is replaced where it stands (all copies of a repeated one become the first), a missing
/// one is appended with the line ending the file uses (CRLF when it has one, else LF) after the
/// last line is terminated.
pub fn write_env(dir: &Path, files: &HookFiles) -> io::Result<EnvChange> {
    let path = dir.join(".env");
    let old = read_env(&path)?;
    let text = old.clone().unwrap_or_default();
    let eol: &[u8] = if text.windows(2).any(|w| w == b"\r\n") {
        b"\r\n"
    } else {
        b"\n"
    };
    let wanted = [
        format!("{JOB_STARTED_VAR}={}", files.started.display()),
        format!("{JOB_COMPLETED_VAR}={}", files.completed.display()),
    ];
    let mut out: Vec<u8> = Vec::with_capacity(text.len());
    let mut placed = [false; 2];
    for segment in text.split_inclusive(|b| *b == b'\n') {
        let (line, ending) = body(segment);
        match our_var(line) {
            None => out.extend_from_slice(segment),
            Some(at) if !placed[at] => {
                placed[at] = true;
                out.extend_from_slice(wanted[at].as_bytes());
                out.extend_from_slice(ending);
            }
            Some(_) => {}
        }
    }
    for (at, line) in wanted.iter().enumerate() {
        if placed[at] {
            continue;
        }
        if !out.is_empty() && !out.ends_with(b"\n") {
            out.extend_from_slice(eol);
        }
        out.extend_from_slice(line.as_bytes());
        out.extend_from_slice(eol);
    }
    if old.as_deref() == Some(out.as_slice()) {
        return Ok(EnvChange::Unchanged);
    }
    std::fs::write(&path, out)?;
    Ok(EnvChange::Changed)
}

/// Whether `<dir>/.env` has a line for each of the two hook variables.
pub fn env_sets_both_hooks(dir: &Path) -> bool {
    let Ok(Some(text)) = read_env(&dir.join(".env")) else {
        return false;
    };
    let mut seen = [false; 2];
    for segment in text.split_inclusive(|b| *b == b'\n') {
        if let Some(at) = our_var(body(segment).0) {
            seen[at] = true;
        }
    }
    seen == [true, true]
}

/// Removes from `<dir>/.env` the lines of the two hook variables whose value is the path of the
/// matching file of `files` (what `unmanaged add` wrote) and keeps every other byte, the file
/// even when it ends up empty. The answer lists the lines of those variables that point
/// elsewhere and were left (`NAME=value`).
pub fn remove_env(dir: &Path, files: &HookFiles) -> io::Result<(EnvChange, Vec<String>)> {
    let path = dir.join(".env");
    let Some(text) = read_env(&path)? else {
        return Ok((EnvChange::Unchanged, Vec::new()));
    };
    let ours = [
        files.started.display().to_string(),
        files.completed.display().to_string(),
    ];
    let mut out: Vec<u8> = Vec::with_capacity(text.len());
    let mut left = Vec::new();
    for segment in text.split_inclusive(|b| *b == b'\n') {
        let line = body(segment).0;
        let Some(at) = our_var(line) else {
            out.extend_from_slice(segment);
            continue;
        };
        let value = line
            .split(|b| *b == b'=')
            .skip(1)
            .collect::<Vec<_>>()
            .join(&b'=');
        if value.trim_ascii() != ours[at].as_bytes() {
            left.push(String::from_utf8_lossy(line).trim().to_string());
            out.extend_from_slice(segment);
        }
    }
    if out == text {
        return Ok((EnvChange::Unchanged, left));
    }
    std::fs::write(&path, out)?;
    Ok((EnvChange::Changed, left))
}

enum Owner {
    Absent,
    Runner(String),
    Foreign,
}

fn owner_of(path: &Path) -> io::Result<Owner> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Owner::Absent),
        Err(e) => return Err(e),
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.lines();
    let mut first = lines.next().unwrap_or_default();
    if first.starts_with("#!") {
        first = lines.next().unwrap_or_default();
    }
    Ok(match first.strip_prefix(MARKER) {
        Some(name) => Owner::Runner(name.to_string()),
        None => Owner::Foreign,
    })
}

/// Fails, writing nothing, when a hook file of `dir` exists and was not written by
/// `unmanaged add` (it has no marker line), or was written for another runner than `name`.
pub fn check_hooks(os: Os, dir: &Path, name: &str) -> io::Result<()> {
    let files = HookFiles::of(os, dir);
    for path in [&files.started, &files.completed] {
        match owner_of(path)? {
            Owner::Foreign => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "{} exists and is not written by localrunner; nothing is written",
                        path.display()
                    ),
                ))
            }
            Owner::Runner(other) if other != name => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "{} belongs to unmanaged runner {other}, which uses this directory; one Actions runner directory serves one registration: remove {other} first (localrunner unmanaged remove {other}); nothing is written",
                        path.display()
                    ),
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

/// What `remove_hooks` did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HooksRemoval {
    /// The hook files it deleted.
    pub removed: Vec<PathBuf>,
    /// The hook files it left, each with the reason.
    pub left: Vec<(PathBuf, String)>,
}

/// Deletes the hook scripts of `dir` that carry the marker of runner `name`, leaves any other
/// file alone (and says which and why), and then `hooks` itself when it is empty; a file that
/// is not there is not an error. A file that cannot be read or deleted stops it: the error comes
/// with what was removed and left before it.
pub fn remove_hooks(
    os: Os,
    dir: &Path,
    name: &str,
) -> Result<HooksRemoval, (HooksRemoval, io::Error)> {
    let files = HookFiles::of(os, dir);
    let mut done = HooksRemoval::default();
    for path in [&files.started, &files.completed] {
        let owner = match owner_of(path) {
            Ok(owner) => owner,
            Err(e) => return Err((done, with_path(path, e))),
        };
        match owner {
            Owner::Absent => {}
            Owner::Runner(owner) if owner == name => match std::fs::remove_file(path) {
                Ok(()) => done.removed.push(path.clone()),
                Err(e) => return Err((done, with_path(path, e))),
            },
            Owner::Runner(owner) => done.left.push((
                path.clone(),
                format!("it belongs to unmanaged runner {owner}"),
            )),
            Owner::Foreign => done.left.push((
                path.clone(),
                "it was not written by localrunner".to_string(),
            )),
        }
    }
    if let Some(parent) = files.started.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(done)
}

fn with_path(path: &Path, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("{}: {e}", path.display()))
}

/// The hooks of one registration that `uninstall` takes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakeBack {
    /// The name of the registration.
    pub name: String,
    /// The directory of the Actions runner.
    pub dir: PathBuf,
    scripts: Vec<PathBuf>,
}

/// What `uninstall` of the binary `exe` has to do with the hooks of runner `name` in `dir`, having
/// changed nothing: `None` when the directory is gone, the hooks call another binary that stays,
/// or neither the `.env` lines nor a script of this registration are there. An error is why the
/// hooks cannot be taken back: they cannot be read or written.
pub fn plan_take_back(os: Os, dir: &Path, name: &str, exe: &Path) -> io::Result<Option<TakeBack>> {
    match std::fs::metadata(dir) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(with_path(dir, e)),
    }
    let read = |path: &Path| std::fs::read(path);
    let called = hook_binaries(os, dir, name, &read).map_err(io::Error::other)?;
    let stays = |other: &PathBuf| {
        !same_binary(os, other, exe)
            && !matches!(std::fs::metadata(other), Err(e) if e.kind() == io::ErrorKind::NotFound)
    };
    if !called.is_empty() && called.iter().all(stays) {
        return Ok(None);
    }
    let env = dir.join(".env");
    let text = read_env(&env)
        .map_err(|e| with_path(&env, e))?
        .unwrap_or_default();
    let files = HookFiles::of(os, dir);
    let mut scripts = Vec::new();
    let mut in_env = false;
    for (at, path) in [files.started, files.completed].into_iter().enumerate() {
        let wanted = path.display().to_string();
        let set = text.split_inclusive(|b| *b == b'\n').any(|segment| {
            let line = body(segment).0;
            our_var(line) == Some(at)
                && line
                    .split(|b| *b == b'=')
                    .skip(1)
                    .collect::<Vec<_>>()
                    .join(&b'=')
                    .trim_ascii()
                    == wanted.as_bytes()
        });
        in_env |= set;
        match owner_of(&path).map_err(|e| with_path(&path, e))? {
            Owner::Runner(owner) if owner == name => scripts.push(path),
            Owner::Absent if set => scripts.push(path),
            _ => {}
        }
    }
    if scripts.is_empty() && !in_env {
        return Ok(None);
    }
    for path in &scripts {
        replaceable(path).map_err(|e| with_path(path, e))?;
    }
    if in_env {
        writable(&env).map_err(|e| with_path(&env, e))?;
    }
    Ok(Some(TakeBack {
        name: name.to_string(),
        dir: dir.to_path_buf(),
        scripts,
    }))
}

fn writable(path: &Path) -> io::Result<()> {
    match std::fs::OpenOptions::new().append(true).open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    if let Some(parent) = existing_parent(path) {
        writable_directory(parent)?;
    }
    Ok(())
}

#[cfg(any(unix, windows))]
fn existing_parent(path: &Path) -> Option<&Path> {
    path.ancestors().skip(1).find(|a| a.exists())
}

#[cfg(unix)]
fn writable_directory(dir: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
    match unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

#[cfg(not(windows))]
fn replaceable(path: &Path) -> io::Result<()> {
    writable(path)
}

#[cfg(windows)]
fn replaceable(path: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const DELETE_ON_CLOSE: u32 = 0x0400_0000;
    writable(path)?;
    match std::fs::OpenOptions::new().access_mode(DELETE).open(path) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    if let Some(parent) = existing_parent(path) {
        let probe = parent.join(format!(".localrunner-probe-{}", std::process::id()));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .access_mode(GENERIC_WRITE | DELETE)
            .custom_flags(DELETE_ON_CLOSE)
            .open(probe)?;
    }
    Ok(())
}

/// Replaces the scripts of `plan` with stubs that do nothing and succeed, then removes the `.env`
/// lines that point at them: a running Actions runner read `.env` when it started and goes on
/// calling the scripts until it is restarted.
pub fn take_back(os: Os, plan: &TakeBack) -> io::Result<()> {
    for path in &plan.scripts {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| with_path(parent, e))?;
        }
        put(path, &stub(os, &plan.name), os != Os::Windows).map_err(|e| with_path(path, e))?;
    }
    remove_env(&plan.dir, &HookFiles::of(os, &plan.dir))
        .map_err(|e| with_path(&plan.dir.join(".env"), e))?;
    Ok(())
}
