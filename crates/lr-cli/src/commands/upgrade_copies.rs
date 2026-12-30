//! The localrunner binaries of other installations that the job hooks of this machine call, as
//! `upgrade` treats them: it finds them through the registrations of the unmanaged runners, names
//! them with their versions, and with administrator rights replaces those of other OS users, each
//! as its owner, so ownership and mode do not change. Nothing of another user is run as root.

use super::rights::Need;
use super::upgrade_cmd::parse_version;
use super::upgrade_hooks::{refresh_one, Registration, Registrations};
use crate::config_edit::command_words;
use crate::doctor::OwnersCopy;
use crate::os_service::programs::{program_path, UNIX_DIRS};
use crate::os_service::Os;
use crate::render::Level;
use crate::unmanaged_hooks::{hook_binaries, review_hooks, same_binary, HookFlags, HookState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The script that replaces the file of its first argument with standard input: it writes a new
/// file beside it, checks the size (second argument) and, when the third is not empty, that the
/// new file runs and prints this version, gives it the group and the mode of the old one and
/// renames it over. A link is followed; a file of another user is refused. SIGTERM ends it with an
/// error before the renaming and does nothing after, so the exit code tells which file is there.
pub const REPLACE: &str = r#"set -eu
real=$(readlink -f "$1" 2>/dev/null) || real=$1
[ -O "$real" ] || { echo "$real belongs to another user" >&2; exit 1; }
new=$(mktemp "$real.new.XXXXXX")
trap 'rm -f "$new"' EXIT
trap 'exit 1' HUP INT TERM
cat > "$new"
[ "$(wc -c < "$new" | tr -d ' ')" = "$2" ] || { echo "the new file is not complete" >&2; exit 1; }
chgrp "$(stat -c %g "$real" 2>/dev/null || stat -f %g "$real")" "$new"
chmod "$(stat -c %a "$real" 2>/dev/null || stat -f %Lp "$real")" "$new"
if [ -n "$3" ]; then
  got=$("$new" --version)
  case "$got" in
    "localrunner $3" | "localrunner $3 "*) ;;
    *) echo "the new file does not report version $3" >&2; exit 1 ;;
  esac
fi
trap '' HUP INT TERM
mv -f "$new" "$real"
"#;

/// The OS user a command runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum As {
    /// The administrator; only for looking up who owns a path.
    Root,
    /// The user with this uid.
    Uid(u32),
    /// The user with this login name.
    Name(String),
}

/// What a command reads from its standard input.
#[derive(Debug, Clone, Copy)]
pub enum Input<'a> {
    /// Nothing.
    Empty,
    /// This text.
    Text(&'a str),
    /// The content of this file, opened by this process.
    File(&'a Path),
}

/// How a command ended.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ran {
    /// The exit code.
    pub code: i32,
    /// Standard output.
    pub out: Vec<u8>,
    /// Standard error.
    pub err: String,
}

/// The files and the users of a machine.
pub trait Machine: Send + Sync {
    /// The content of `path`, read as this user.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// The uid that owns `path`, links followed, as this user sees it.
    fn owner(&self, path: &Path) -> io::Result<u32>;
    /// The uid of this process.
    fn me(&self) -> u32;
    /// The login name of `uid`.
    fn user(&self, uid: u32) -> String;
    /// Runs `argv` as `who`: directly as this user, through `sudo` as any other. An error when it
    /// could not be started or the rights were refused.
    fn run_as(&self, who: &As, argv: &[&str], input: Input<'_>) -> Result<Ran, String>;
}

/// The binaries of one `upgrade`.
#[derive(Debug, Clone)]
pub struct Binaries {
    /// The binary of this installation.
    pub installed: PathBuf,
    /// The file that holds the new version.
    pub source: PathBuf,
    /// The version installed before, when it is known.
    pub old: Option<String>,
    /// The new version.
    pub new: String,
}

/// Whose a copy is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Keeper {
    /// The OS user whose Actions runner calls it, not this one: `upgrade` replaces it as that user.
    Runner(u32),
    /// This user, in another directory.
    Me,
    /// Somebody else, or it is not known who.
    Other(Option<u32>),
}

/// How the version of a copy compares with the new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Age {
    /// The new version.
    Current,
    /// A later one.
    Newer,
    /// An earlier one.
    Old,
    /// It could not be read.
    Unknown,
}

/// A localrunner binary of another installation that job hooks call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Copy {
    /// Where the hooks call it.
    pub path: PathBuf,
    /// Whose it is.
    pub keeper: Keeper,
    /// The login name of its owner.
    pub user: Option<String>,
    /// The version it has.
    pub version: Option<String>,
    /// Why the version could not be read by running it.
    pub unread: Option<String>,
    /// The runners whose hooks call it.
    pub runners: Vec<Registration>,
    /// Hook scripts that call it are not what the new version writes.
    pub old_hooks: bool,
}

/// What `upgrade` found before it changed anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Found {
    /// The OS of the machine.
    pub os: Os,
    /// The broker is an OS service.
    pub service: bool,
    /// The registrations of the broker of this machine.
    pub registrations: Registrations,
    /// The copies.
    pub copies: Vec<Copy>,
    /// The runners whose hook scripts this user cannot read.
    pub hidden: Vec<Registration>,
}

/// What is left after the copies were updated.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finished {
    /// The registrations whose hooks belong to this installation.
    pub registrations: Registrations,
    /// Every registration of the broker of this machine.
    pub all: Registrations,
    /// What was done and what is left to the user.
    pub lines: Vec<(Level, String)>,
    /// A copy is still outdated.
    pub left: bool,
    /// A part of the node could not be checked.
    pub unchecked: bool,
}

impl Finished {
    /// Nothing was looked at.
    pub fn untouched(registrations: Registrations) -> Finished {
        Finished {
            all: registrations.clone(),
            registrations,
            lines: Vec::new(),
            left: false,
            unchecked: false,
        }
    }

    /// Whether the node is known to be, or may be, updated only partly: always with an outdated
    /// copy; with a part that could not be checked only when the broker is an OS service.
    pub fn partly(&self, service: bool) -> bool {
        let unknown = matches!(self.registrations, Registrations::Unknown(_));
        self.left || service && (self.unchecked || unknown)
    }
}

/// How a version text compares with `new`.
pub fn age(version: Option<&str>, new: &str) -> Age {
    let number = |text: &str| parse_version(text).map(|v| v.number);
    match version {
        None => Age::Unknown,
        Some(v) if v == new => Age::Current,
        Some(v) if number(v) > number(new) => Age::Newer,
        Some(_) => Age::Old,
    }
}

impl Copy {
    fn age(&self, new: &str) -> Age {
        age(self.version.as_deref(), new)
    }

    fn version_text(&self) -> &str {
        self.version.as_deref().unwrap_or("version unknown")
    }

    fn named(&self) -> String {
        match &self.user {
            Some(user) => format!("{} (OS user {user})", self.path.display()),
            None => self.path.display().to_string(),
        }
    }

    /// The command that updates this copy by hand.
    pub fn command(&self, os: Os, installed: &Path) -> String {
        let path = self.path.display().to_string();
        let dir = self.path.parent().unwrap_or(Path::new("/"));
        let upgrade = [
            path.clone(),
            "upgrade".into(),
            "--dir".into(),
            dir.display().to_string(),
        ];
        let words: Vec<String> = match (self.keeper, &self.user) {
            _ if os == Os::Windows => upgrade.to_vec(),
            (Keeper::Me, _) | (Keeper::Other(None), _) => upgrade.to_vec(),
            (Keeper::Other(Some(0)), _) => vec![
                "sudo".into(),
                "install".into(),
                "-m".into(),
                "755".into(),
                installed.display().to_string(),
                path,
            ],
            (Keeper::Runner(uid) | Keeper::Other(Some(uid)), user) => {
                let user = user.clone().unwrap_or_else(|| format!("#{uid}"));
                ["sudo".to_string(), "-u".into(), user, "-H".into()]
                    .into_iter()
                    .chain(upgrade)
                    .collect()
            }
        };
        let line = command_words(os, &words);
        match self.keeper {
            Keeper::Other(None) => format!("{line} (as the OS user it belongs to)"),
            _ => line,
        }
    }
}

impl Found {
    /// A machine where nothing was found.
    pub fn nothing() -> Found {
        Found {
            os: Os::current(),
            service: false,
            registrations: Registrations::Known(Vec::new()),
            copies: Vec::new(),
            hidden: Vec::new(),
        }
    }

    fn unread(&self) -> Option<&str> {
        match &self.registrations {
            Registrations::Unknown(why) => Some(why),
            Registrations::Known(_) => None,
        }
    }

    fn to_replace(&self, new: &str) -> impl Iterator<Item = &Copy> {
        let new = new.to_string();
        self.copies.iter().filter(move |c| {
            matches!(c.keeper, Keeper::Runner(_)) && matches!(c.age(&new), Age::Old | Age::Unknown)
        })
    }

    /// Why `upgrade` to `new` needs administrator rights for the copies; `None` when there is nothing
    /// to do with them, and on Windows, where nothing runs as another user without a password.
    pub fn why_rights(&self, new: &str) -> Option<String> {
        if self.os == Os::Windows {
            return None;
        }
        let mut parts = Vec::new();
        let copies: Vec<String> = self.to_replace(new).map(Copy::named).collect();
        if !copies.is_empty() {
            parts.push(format!("replace, as its owner, {}", copies.join(", ")));
        }
        let hooks: Vec<&str> = self
            .copies
            .iter()
            .filter(|c| c.old_hooks && c.age(new) == Age::Current)
            .filter(|c| matches!(c.keeper, Keeper::Runner(_)))
            .flat_map(|c| c.runners.iter().map(|r| r.name.as_str()))
            .collect();
        if !hooks.is_empty() {
            parts.push(format!(
                "write the outdated job hooks of {} again as their owner",
                hooks.join(", ")
            ));
        }
        if !self.hidden.is_empty() {
            parts.push(format!(
                "read the job hooks of {} and replace the outdated copies they call, as their owner",
                names(&self.hidden)
            ));
        }
        if self.service && self.unread().is_some() {
            parts.push(
                "read the unmanaged runners registered in the broker service and replace the outdated copies their hooks call, as their owner"
                    .into(),
            );
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    /// The lines of the plan of `upgrade` to `new`; `no_elevate` leaves the steps to the user.
    pub fn plan(&self, new: &str, installed: &Path, no_elevate: bool) -> Vec<String> {
        let mut out = Vec::new();
        let rights = self.os != Os::Windows && !no_elevate;
        if !self.copies.is_empty() {
            out.push("other localrunner binaries that job hooks of this machine call:".into());
        }
        for copy in &self.copies {
            let then = match (copy.age(new), copy.keeper) {
                (Age::Current, _) => "current".to_string(),
                (Age::Newer, _) => format!("newer than {new}, left alone"),
                (_, Keeper::Runner(_)) if rights => {
                    "updated as its owner (needs administrator rights)".into()
                }
                _ => format!("not updated; run: {}", copy.command(self.os, installed)),
            };
            out.push(format!(
                "  {}: {}, {then}",
                copy.named(),
                copy.version_text()
            ));
        }
        if !self.hidden.is_empty() {
            let then = match rights {
                true => "looked up and updated with administrator rights",
                false => "not checked, the node may be updated only partly",
            };
            out.push(format!(
                "job hooks of {} cannot be read by this user: the localrunner they call is {then}",
                names(&self.hidden)
            ));
        }
        if let (true, Some(why)) = (self.service, self.unread()) {
            let then = match rights {
                true => "read with administrator rights",
                false => "not checked, the node may be updated only partly",
            };
            out.push(format!(
                "unmanaged runners of the broker service cannot be read ({why}): {then}"
            ));
        }
        out
    }
}

/// The elevated step of `upgrade` that updates the copies, for the reason `why`.
pub fn need(why: &str) -> Need<'_> {
    Need {
        what: "update of other localrunner binaries",
        why,
    }
}

fn names(runners: &[Registration]) -> String {
    let named: Vec<String> = runners
        .iter()
        .map(|r| format!("{} ({})", r.name, r.dir))
        .collect();
    named.join(", ")
}

fn checked(ran: Ran) -> Result<Vec<u8>, String> {
    match ran.code {
        0 => Ok(ran.out),
        code => {
            let why: Vec<&str> = ran
                .err
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            Err(match why.is_empty() {
                true => format!("exit code {code}"),
                false => why.join("; "),
            })
        }
    }
}

fn run(m: &dyn Machine, who: &As, argv: &[&str], input: Input<'_>) -> Result<Vec<u8>, String> {
    m.run_as(who, argv, input).and_then(checked)
}

fn owner_of(m: &dyn Machine, path: &Path, rights: bool) -> io::Result<u32> {
    match m.owner(path) {
        Err(e) if rights && e.kind() == io::ErrorKind::PermissionDenied => {
            let listed = run(
                m,
                &As::Root,
                &["ls", "-ndL", &path.display().to_string()],
                Input::Empty,
            )
            .map_err(io::Error::other)?;
            String::from_utf8_lossy(&listed)
                .split_whitespace()
                .nth(2)
                .and_then(|uid| uid.parse().ok())
                .ok_or(e)
        }
        other => other,
    }
}

fn read_as(m: &dyn Machine, path: &Path, owner: Option<u32>) -> io::Result<Vec<u8>> {
    match (m.read(path), owner) {
        (Err(e), Some(uid)) if uid != 0 && e.kind() == io::ErrorKind::PermissionDenied => {
            let script = r#"[ -e "$1" ] || exit 44; exec cat "$1""#;
            let path = path.display().to_string();
            let ran = m
                .run_as(
                    &As::Uid(uid),
                    &["sh", "-c", script, "sh", &path],
                    Input::Empty,
                )
                .map_err(io::Error::other)?;
            match ran.code {
                44 => Err(io::ErrorKind::NotFound.into()),
                _ => checked(ran).map_err(io::Error::other),
            }
        }
        (read, _) => read,
    }
}

fn version_as(m: &dyn Machine, path: &Path, who: &As) -> Result<String, String> {
    let out = run(
        m,
        who,
        &[&path.display().to_string(), "--version"],
        Input::Empty,
    )?;
    let text = String::from_utf8_lossy(&out);
    text.lines()
        .next()
        .and_then(|line| line.strip_prefix("localrunner "))
        .and_then(parse_version)
        .map(|version| version.text)
        .ok_or_else(|| "it does not report a version of localrunner".into())
}

/// What `doctor` can tell about the binary `copy` that the hook file `hook` calls: `None` unless
/// both belong to one user other than this one. A copy with the bytes of `exe` is not run; any
/// other is asked for its version only with `rights`, as its owner and never as root.
pub fn owners_copy(
    m: &dyn Machine,
    hook: &Path,
    exe: &Path,
    copy: &Path,
    rights: bool,
) -> Option<OwnersCopy> {
    let owner = m.owner(hook).ok().filter(|uid| *uid != m.me())?;
    if m.owner(copy).ok()? != owner {
        return None;
    }
    let content = m.read(copy).ok();
    if content.is_some() && content == m.read(exe).ok() {
        return Some(OwnersCopy::Identical);
    }
    Some(match (owner, rights) {
        (0, _) => OwnersCopy::Unread("it belongs to root, so it was not run".into()),
        (_, false) => OwnersCopy::Unread(
            "only `localrunner doctor` run as an administrator runs it, as its owner".into(),
        ),
        _ => match version_as(m, copy, &As::Uid(owner)) {
            Ok(version) => OwnersCopy::Version(version),
            Err(why) => OwnersCopy::Unread(why),
        },
    })
}

struct Known {
    content: Vec<u8>,
    version: String,
}

fn known(m: &dyn Machine, b: &Binaries) -> Vec<Known> {
    [(&b.source, Some(&b.new)), (&b.installed, b.old.as_ref())]
        .into_iter()
        .filter_map(|(path, version)| {
            Some(Known {
                content: m.read(path).ok()?,
                version: version?.clone(),
            })
        })
        .collect()
}

fn look_at(
    m: &dyn Machine,
    os: Os,
    b: &Binaries,
    registered: &[Registration],
    rights: bool,
) -> (Vec<Copy>, Vec<(Registration, String)>) {
    let known = known(m, b);
    let mut copies: Vec<Copy> = Vec::new();
    let mut hidden = Vec::new();
    for r in registered {
        let dir = Path::new(&r.dir);
        let dir_owner = owner_of(m, dir, rights).ok();
        let read = |path: &Path| read_as(m, path, dir_owner.filter(|_| rights));
        let paths = match hook_binaries(os, dir, &r.name, &read) {
            Ok(paths) => paths,
            Err(why) => {
                hidden.push((r.clone(), why));
                continue;
            }
        };
        for path in paths {
            if same_binary(os, &path, &b.installed) {
                continue;
            }
            let owner = match owner_of(m, &path, rights) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                owner => owner.ok(),
            };
            let old_hooks = matches!(
                review_hooks(os, dir, &path, &r.name, &HookFlags::default(), &read).state,
                HookState::Outdated(_)
            );
            if let Some(seen) = copies.iter_mut().find(|c| c.path == path) {
                seen.runners.push(r.clone());
                seen.old_hooks |= old_hooks;
                continue;
            }
            let keeper = match owner {
                Some(uid) if uid == m.me() => Keeper::Me,
                Some(uid) if uid != 0 && dir_owner == Some(uid) => Keeper::Runner(uid),
                owner => Keeper::Other(owner),
            };
            let content = m.read(&path).ok();
            let same = known
                .iter()
                .find(|k| content.as_ref() == Some(&k.content))
                .map(|k| k.version.clone());
            let reader = match keeper {
                Keeper::Me | Keeper::Other(Some(0)) if m.me() != 0 => Some(m.me()),
                Keeper::Runner(uid) if rights => Some(uid),
                _ => None,
            };
            let (version, unread) = match (same, reader) {
                (None, Some(uid)) => match version_as(m, &path, &As::Uid(uid)) {
                    Ok(version) => (Some(version), None),
                    Err(why) => (None, Some(why)),
                },
                (same, _) => (same, None),
            };
            copies.push(Copy {
                path,
                keeper,
                user: owner.map(|uid| m.user(uid)),
                version,
                unread,
                runners: vec![r.clone()],
                old_hooks,
            });
        }
    }
    (copies, hidden)
}

/// Looks, as this user and without any rights, for the copies the hooks of `registrations` call;
/// `service` is whether the broker is an OS service.
pub fn look(
    m: &dyn Machine,
    os: Os,
    b: &Binaries,
    registrations: Registrations,
    service: bool,
) -> Found {
    let (copies, hidden) = match &registrations {
        Registrations::Known(known) => look_at(m, os, b, known, false),
        Registrations::Unknown(_) => Default::default(),
    };
    Found {
        os,
        service,
        registrations,
        copies,
        hidden: hidden.into_iter().map(|(r, _)| r).collect(),
    }
}

fn from_service(m: &dyn Machine, os: Os) -> Result<Vec<Registration>, String> {
    let (exe, account) =
        super::rights::broker_admin_target(os, true).ok_or("not on this operating system")?;
    let out = run(
        m,
        &As::Name(account.into()),
        &[
            &exe.display().to_string(),
            "--state-dir",
            &crate::paths::service_root().display().to_string(),
            "unmanaged",
            "registrations",
        ],
        Input::Empty,
    )?;
    serde_json::from_slice(&out).map_err(|e| format!("unexpected answer: {e}"))
}

fn replace(m: &dyn Machine, uid: u32, path: &Path, b: &Binaries) -> Result<(), String> {
    let size = m
        .read(&b.source)
        .map_err(|e| format!("{}: {e}", b.source.display()))?
        .len();
    let argv = [
        "sh",
        "-c",
        REPLACE,
        "sh",
        &path.display().to_string(),
        &size.to_string(),
        &b.new,
    ];
    run(m, &As::Uid(uid), &argv, Input::File(&b.source)).map(|_| ())
}

fn write_hooks_as(m: &dyn Machine, uid: u32, files: &[(PathBuf, String)]) -> io::Result<()> {
    for (path, text) in files {
        let argv = [
            "sh",
            "-c",
            REPLACE,
            "sh",
            &path.display().to_string(),
            &text.len().to_string(),
            "",
        ];
        run(m, &As::Uid(uid), &argv, Input::Text(text))
            .map_err(|e| io::Error::other(format!("{}: {e}", path.display())))?;
    }
    Ok(())
}

/// The roles that run from `exe` among the command lines `listed`, one per line.
pub fn roles_running(listed: &str, exe: &Path) -> Vec<String> {
    let exe = exe.display().to_string();
    let mut out = BTreeSet::new();
    for line in listed.lines() {
        let Some(rest) = line.trim().strip_prefix(&exe) else {
            continue;
        };
        if !rest.starts_with(' ') {
            continue;
        }
        let words: Vec<&str> = rest.split_whitespace().collect();
        let role = words
            .windows(2)
            .find(|w| w[1] == "run" && ["hub", "broker", "runner"].contains(&w[0]));
        let Some(role) = role else { continue };
        let name = words.windows(2).find(|w| w[0] == "--name").map(|w| w[1]);
        out.insert(match (role[0], name) {
            ("runner", Some(name)) => format!("runner {name}"),
            (role, _) => role.to_string(),
        });
    }
    out.into_iter().collect()
}

fn old_roles(m: &dyn Machine, uid: u32, copy: &Copy) -> Option<(Level, String)> {
    let listed = run(
        m,
        &As::Uid(uid),
        &["ps", "-ww", "-U", &uid.to_string(), "-o", "args="],
        Input::Empty,
    );
    let line = match listed {
        Ok(out) => {
            let roles = roles_running(&String::from_utf8_lossy(&out), &copy.path);
            if roles.is_empty() {
                return None;
            }
            format!(
                "{}: running from it and not restarted: {}; restart them as that user to run the new version",
                copy.named(),
                roles.join(", ")
            )
        }
        Err(why) => format!(
            "{}: not known whether roles run from it ({why}); any that do were not restarted",
            copy.named()
        ),
    };
    Some((Level::Warn, line))
}

/// Updates the copies: with `rights` those of the users whose runners call them, each as its
/// owner, and their outdated hooks; `registrations` are those known now, `first` is what the plan
/// showed. Every copy left behind gets a line with its version and the command that updates it.
pub fn finish(
    m: &dyn Machine,
    b: &Binaries,
    first: &Found,
    registrations: Registrations,
    rights: bool,
) -> Finished {
    let os = first.os;
    let rights = rights && os != Os::Windows;
    let registered = match registrations {
        Registrations::Known(known) => known,
        Registrations::Unknown(why) if rights && first.service => match from_service(m, os) {
            Ok(known) => known,
            Err(e) => {
                return Finished::untouched(Registrations::Unknown(format!("{why}; {e}")));
            }
        },
        unknown => return Finished::untouched(unknown),
    };
    let (mut copies, hidden) = look_at(m, os, b, &registered, rights);
    let mut done = Finished::untouched(Registrations::Known(registered.clone()));
    let mut handled: BTreeSet<String> = BTreeSet::new();
    for copy in &mut copies {
        if copy.version.is_none() && copy.unread.is_none() {
            let before = first.copies.iter().find(|c| c.path == copy.path);
            copy.version = before.and_then(|c| c.version.clone());
        }
        let mut why = copy.unread.clone();
        if let (Keeper::Runner(uid), true, Age::Old) = (copy.keeper, rights, copy.age(&b.new)) {
            match replace(m, uid, &copy.path, b) {
                Ok(()) => {
                    done.lines.push((
                        Level::Info,
                        format!("{}: {} -> {}", copy.named(), copy.version_text(), b.new),
                    ));
                    copy.version = Some(b.new.clone());
                    done.lines.extend(old_roles(m, uid, copy));
                }
                Err(e) => why = Some(e),
            }
        }
        if matches!(copy.age(&b.new), Age::Old | Age::Unknown) {
            done.left = true;
            let why = why.map_or(String::new(), |e| format!(" ({e})"));
            done.lines.push((
                Level::Warn,
                format!(
                    "{}: {}, not updated to {}{why}; run: {}",
                    copy.named(),
                    copy.version_text(),
                    b.new,
                    copy.command(os, &b.installed)
                ),
            ));
        }
        let Keeper::Runner(uid) = copy.keeper else {
            continue;
        };
        for r in &copy.runners {
            handled.insert(r.name.clone());
            if copy.age(&b.new) != Age::Current {
                continue;
            }
            let read = |path: &Path| read_as(m, path, rights.then_some(uid));
            let write = |files: &[(PathBuf, String)]| match rights {
                true => write_hooks_as(m, uid, files),
                false => Err(io::Error::other("they belong to another OS user")),
            };
            let given = HookFlags::default();
            done.lines
                .extend(refresh_one(os, &copy.path, r, &given, &read, &write));
        }
    }
    if !hidden.is_empty() {
        done.unchecked = true;
        let mut whys: Vec<&str> = hidden.iter().map(|(_, why)| why.as_str()).collect();
        whys.dedup();
        let runners: Vec<Registration> = hidden.iter().map(|(r, _)| r.clone()).collect();
        handled.extend(runners.iter().map(|r| r.name.clone()));
        let then = match os {
            Os::Windows => "run `localrunner upgrade` as the OS user whose runners they are",
            _ if rights => "update it by hand as the OS user whose runners they are",
            _ => "run `localrunner upgrade` again and agree to the administrator rights",
        };
        done.lines.push((
            Level::Warn,
            format!(
                "job hooks of {} cannot be read ({}): the localrunner they call was not checked, the node may be updated only partly; {then}",
                names(&runners),
                whys.join("; ")
            ),
        ));
    }
    done.registrations = Registrations::Known(
        registered
            .into_iter()
            .filter(|r| !handled.contains(&r.name))
            .collect(),
    );
    done
}

/// This machine. A command of another user goes through `sudo`, which may ask for the password on
/// a terminal (the prompt goes to the terminal itself, not to the captured output); after a
/// refusal, or after [`OsMachine::stop`], no other command is started.
#[derive(Clone, Default)]
pub struct OsMachine {
    refused: Arc<Mutex<Option<String>>>,
    now: Arc<Mutex<Now>>,
}

#[derive(Default)]
struct Now {
    stopped: bool,
    child: Option<u32>,
}

const LATE: &str = "the time limit has passed";

impl OsMachine {
    /// Starts no more commands and tells the running one to end; `sudo` passes the signal on to its
    /// command. The call of [`Machine::run_as`] returns when the command has ended.
    pub fn stop(&self) {
        let mut now = self.now.lock().unwrap();
        now.stopped = true;
        if let Some(pid) = now.child {
            terminate(pid);
        }
    }
}

#[cfg(unix)]
fn terminate(pid: u32) {
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
}

#[cfg(not(unix))]
fn terminate(_pid: u32) {}

fn drain(from: Option<impl io::Read>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(mut from) = from {
        let _ = from.read_to_end(&mut out);
    }
    out
}

impl Machine for OsMachine {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    #[cfg(unix)]
    fn owner(&self, path: &Path) -> io::Result<u32> {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).map(|m| m.uid())
    }

    #[cfg(not(unix))]
    fn owner(&self, path: &Path) -> io::Result<u32> {
        std::fs::metadata(path)?;
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg(unix)]
    fn me(&self) -> u32 {
        unsafe { libc::geteuid() }
    }

    #[cfg(not(unix))]
    fn me(&self) -> u32 {
        0
    }

    #[cfg(unix)]
    fn user(&self, uid: u32) -> String {
        lr_net::account_of_uid(uid).map_or_else(|| format!("#{uid}"), |(name, _)| name)
    }

    #[cfg(not(unix))]
    fn user(&self, uid: u32) -> String {
        format!("#{uid}")
    }

    fn run_as(&self, who: &As, argv: &[&str], input: Input<'_>) -> Result<Ran, String> {
        use std::io::{IsTerminal, Write};
        use std::process::{Command, Stdio};
        if let Some(why) = self.refused.lock().unwrap().clone() {
            return Err(why);
        }
        let own = *who == As::Uid(self.me());
        let root = cfg!(unix) && self.me() == 0;
        let mut command = match (own, root) {
            (true, _) => Command::new(argv[0]),
            (false, false) => Command::new("sudo"),
            (false, true) => Command::new(program_path("sudo")?),
        };
        if root {
            command.env("PATH", UNIX_DIRS.join(":"));
        }
        if own {
            command.args(&argv[1..]);
        } else {
            command.args(sudo_args(
                who,
                |uid| self.user(uid),
                std::io::stdin().is_terminal(),
                argv,
            ));
            command.current_dir("/");
        }
        command.stdin(match input {
            Input::Empty => Stdio::null(),
            Input::Text(_) => Stdio::piped(),
            Input::File(path) => Stdio::from(
                std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?,
            ),
        });
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let _pause = (!own).then(super::slow::pause);
        let mut now = self.now.lock().unwrap();
        if now.stopped {
            return Err(LATE.into());
        }
        let mut child = command.spawn().map_err(|e| match (own, e.kind()) {
            (false, io::ErrorKind::NotFound) => "sudo is not installed".to_string(),
            _ => format!("cannot start {}: {e}", argv[0]),
        })?;
        now.child = Some(child.id());
        drop(now);
        if let (Input::Text(text), Some(mut stdin)) = (input, child.stdin.take()) {
            let _ = stdin.write_all(text.as_bytes());
        }
        let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
        let (out, err) = std::thread::scope(|s| {
            let err = s.spawn(|| drain(stderr));
            (drain(stdout), err.join().unwrap_or_default())
        });
        let stopped = {
            let mut now = self.now.lock().unwrap();
            now.child = None;
            now.stopped
        };
        let status = child.wait().map_err(|e| e.to_string())?;
        if stopped && !status.success() {
            return Err(LATE.into());
        }
        let ran = Ran {
            code: status.code().unwrap_or(-1),
            out,
            err: String::from_utf8_lossy(&err).into_owned(),
        };
        if !own && ran.code == 1 && ran.err.lines().any(|l| l.starts_with("sudo: ")) {
            let why = ran.err.trim().replace('\n', "; ");
            *self.refused.lock().unwrap() = Some(why.clone());
            return Err(why);
        }
        Ok(ran)
    }
}

/// This machine as the user `user` sees it, in a process that has the rights already: a file that
/// user cannot read is refused to it too, and every command runs as the user it is for. Only
/// `source`, the file to install from, is read by the process itself.
#[derive(Clone)]
pub struct ForUser {
    machine: OsMachine,
    user: u32,
    source: PathBuf,
}

impl ForUser {
    /// The machine for the user with the uid `user`.
    pub fn new(user: u32, source: PathBuf) -> ForUser {
        ForUser {
            machine: OsMachine::default(),
            user,
            source,
        }
    }

    /// See [`OsMachine::stop`].
    pub fn stop(&self) {
        self.machine.stop();
    }
}

impl Machine for ForUser {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path == self.source {
            return self.machine.read(path);
        }
        self.machine.owner(path)?;
        let argv = ["cat", "--", &path.display().to_string()];
        let ran = self
            .machine
            .run_as(&As::Uid(self.user), &argv, Input::Empty)
            .map_err(io::Error::other)?;
        match ran.code {
            0 => Ok(ran.out),
            _ => Err(io::ErrorKind::PermissionDenied.into()),
        }
    }

    fn owner(&self, path: &Path) -> io::Result<u32> {
        self.machine.owner(path)
    }

    fn me(&self) -> u32 {
        self.user
    }

    fn user(&self, uid: u32) -> String {
        self.machine.user(uid)
    }

    fn run_as(&self, who: &As, argv: &[&str], input: Input<'_>) -> Result<Ran, String> {
        self.machine.run_as(who, argv, input)
    }
}

/// The arguments of `sudo` that run `argv` as `who`; `name` gives the login name of a uid. Without a
/// `terminal` it never asks for a password.
pub fn sudo_args(
    who: &As,
    name: impl Fn(u32) -> String,
    terminal: bool,
    argv: &[&str],
) -> Vec<String> {
    let mut out = Vec::new();
    if !terminal {
        out.push("-n".to_string());
    }
    let user = match who {
        As::Root => None,
        As::Uid(uid) => Some(name(*uid)),
        As::Name(name) => Some(name.clone()),
    };
    if let Some(user) = user {
        out.extend(["-u".to_string(), user, "-H".into()]);
    }
    out.push("--".into());
    out.extend(argv.iter().map(|a| a.to_string()));
    out
}
