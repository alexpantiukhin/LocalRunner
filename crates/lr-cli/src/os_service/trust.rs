//! The broker service's state directory must be controlled by the service and the
//! administrators only (spec 10.3): one that someone else created, linked elsewhere or opened
//! up is refused before anything is copied into it, then it is closed.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// What decides whether a file or directory can be trusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    /// A symbolic link, junction or other reparse point.
    pub link: bool,
    /// Owner principal (SID on Windows, uid on Unix).
    pub owner: Option<String>,
    /// Who else may write: SIDs of explicit allow entries on Windows, `group` or `others` for
    /// write bits on Unix; `None` when anyone may (no DACL) or the list cannot be read.
    pub writers: Option<Vec<String>>,
    /// Hard links of a file (1 for a directory): a second name may be someone else's file.
    pub hard_links: u64,
}

/// `Ok` when `facts` show `path` is controlled by `trusted` principals only.
pub fn judge(path: &Path, facts: &Facts, trusted: &[String]) -> Result<(), String> {
    let known = |p: &str| trusted.iter().any(|t| t.eq_ignore_ascii_case(p));
    let fix = "remove it (or fix it as administrator) and install again";
    if facts.link {
        return Err(format!("{} is a link or junction; {fix}", path.display()));
    }
    if facts.hard_links > 1 {
        return Err(format!(
            "{} has {} hard links; {fix}",
            path.display(),
            facts.hard_links
        ));
    }
    match &facts.owner {
        Some(o) if known(o) => {}
        Some(o) => {
            return Err(format!(
                "{} is owned by {o}, not by an administrator or the service; {fix}",
                path.display()
            ))
        }
        None => return Err(format!("{} has no owner; {fix}", path.display())),
    }
    match &facts.writers {
        None => Err(format!(
            "{} lets anyone in or its access list cannot be read; {fix}",
            path.display()
        )),
        Some(w) => match w.iter().find(|w| !known(w)) {
            Some(other) => Err(format!(
                "{} grants access to {other}; {fix}",
                path.display()
            )),
            None => Ok(()),
        },
    }
}

/// What lets a user other than root replace the Unix service binary: `chain` is the binary and
/// its parent directories with their [`Facts`]. `None` when only root can. The mode of a link
/// says nothing, so only its owner counts: what it leads to belongs in the chain.
pub fn judge_service_binary(chain: &[(PathBuf, Facts)]) -> Option<String> {
    let found: Vec<String> = chain
        .iter()
        .filter_map(|(path, facts)| {
            let path = path.display();
            match (&facts.owner, &facts.writers) {
                (Some(owner), _) if owner != "0" => Some(format!("{path} is owned by uid {owner}")),
                (_, Some(writers)) if !facts.link && !writers.is_empty() => {
                    Some(format!("{path} is writable by {}", writers.join(" and ")))
                }
                _ => None,
            }
        })
        .collect();
    (!found.is_empty()).then(|| found.join("; "))
}

const LINKS_MAX: usize = 40;

/// Every directory entry the OS uses to find `path`, starting `depth` entries above its end: a
/// link is followed by the entries of its target, as the OS walks them.
fn looked_up(path: &Path, depth: usize) -> Vec<PathBuf> {
    let parts: Vec<_> = path.components().collect();
    let (above, below) = parts.split_at(parts.len().saturating_sub(depth));
    let mut at: PathBuf = above.iter().collect();
    if !above.is_empty() {
        at = std::fs::canonicalize(&at).unwrap_or(at);
    }
    let mut left: VecDeque<PathBuf> = below.iter().map(PathBuf::from).collect();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut links = 0;
    while let Some(next) = left.pop_front() {
        match next.to_str() {
            Some(".") => continue,
            Some("..") => {
                at.pop();
                continue;
            }
            _ => {}
        }
        let entry = at.join(&next);
        if !seen.contains(&entry) {
            seen.push(entry.clone());
        }
        match std::fs::read_link(&entry) {
            Ok(target) if links < LINKS_MAX => {
                links += 1;
                for part in target.components().rev() {
                    left.push_front(PathBuf::from(part.as_os_str()));
                }
            }
            _ => at = entry,
        }
    }
    seen
}

/// [`judge_service_binary`] of the last `depth` entries of the path `binary` and of everything
/// the links among them lead to; an entry that cannot be read is skipped.
pub fn service_binary_problem(binary: &Path, depth: usize) -> Option<String> {
    let chain: Vec<(PathBuf, Facts)> = looked_up(binary, depth)
        .into_iter()
        .filter_map(|p| {
            let facts = facts(&p).ok()?;
            Some((p, facts))
        })
        .collect();
    judge_service_binary(&chain)
}

#[cfg(unix)]
fn c_name(name: &std::ffi::OsStr) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(std::io::Error::other)
}

#[cfg(unix)]
fn open_at(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    flags: libc::c_int,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let flags = flags | libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    match unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) } {
        fd if fd < 0 => Err(std::io::Error::last_os_error()),
        fd => Ok(unsafe { std::fs::File::from_raw_fd(fd) }),
    }
}

#[cfg(unix)]
fn open_dir_at(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    create: bool,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    match open_at(dir, name, libc::O_DIRECTORY) {
        Err(e) if create && e.kind() == std::io::ErrorKind::NotFound => {
            if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o755) } != 0 {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(e);
                }
            }
            open_at(dir, name, libc::O_DIRECTORY)
        }
        opened => opened,
    }
}

/// The target of the link `name` in `dir`; `None` when it is no link. The flag says whether only
/// root can have put it there.
#[cfg(unix)]
fn link_at(dir: &std::fs::File, name: &std::ffi::CStr) -> std::io::Result<Option<(PathBuf, bool)>> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::MetadataExt;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    let found = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if found != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFLNK {
        return Ok(None);
    }
    let mut target = vec![0u8; libc::PATH_MAX as usize];
    let len = unsafe {
        libc::readlinkat(
            dir.as_raw_fd(),
            name.as_ptr(),
            target.as_mut_ptr().cast(),
            target.len(),
        )
    };
    let Ok(len) = usize::try_from(len) else {
        return Err(std::io::Error::last_os_error());
    };
    target.truncate(len);
    let holder = dir.metadata()?;
    let roots = stat.st_uid == 0 && holder.uid() == 0 && holder.mode() & 0o022 == 0;
    Ok(Some((std::ffi::OsString::from_vec(target).into(), roots)))
}

/// Opens the directory that holds the last component of `path`, one component after another from
/// the root and each through the descriptor of the one before, so nothing on the way can be
/// exchanged meanwhile. A link on the way is followed only when none but root can have put it there
/// (`/var` of macOS). With `create` missing directories are made.
#[cfg(unix)]
fn open_holder(path: &Path, create: bool) -> Result<(std::fs::File, std::ffi::CString), String> {
    let names = |p: &Path| -> Vec<std::ffi::OsString> {
        p.components()
            .filter(|c| {
                !matches!(
                    c,
                    std::path::Component::RootDir | std::path::Component::CurDir
                )
            })
            .map(|c| c.as_os_str().to_os_string())
            .collect()
    };
    let root = || std::fs::File::open("/").map_err(|e| format!("/: {e}"));
    if !path.is_absolute() {
        return Err(format!("{} is not an absolute path", path.display()));
    }
    let mut left: VecDeque<std::ffi::OsString> = names(path).into();
    let (mut at, mut seen) = (root()?, PathBuf::from("/"));
    let mut links = 0;
    while let Some(name) = left.pop_front() {
        let here = seen.join(&name);
        let failed = |e: std::io::Error| format!("{}: {e}", here.display());
        let c = c_name(&name).map_err(failed)?;
        if left.is_empty() {
            return Ok((at, c));
        }
        match open_dir_at(&at, &c, create) {
            Ok(dir) => {
                at = dir;
                if name == ".." {
                    seen.pop();
                } else {
                    seen = here;
                }
            }
            Err(e) => match link_at(&at, &c).map_err(failed)? {
                Some((target, true)) if links < LINKS_MAX => {
                    links += 1;
                    if target.is_absolute() {
                        (at, seen) = (root()?, PathBuf::from("/"));
                    }
                    for part in names(&target).into_iter().rev() {
                        left.push_front(part);
                    }
                }
                Some(_) => return Err(not_followed(&here)),
                None => return Err(failed(e)),
            },
        }
    }
    Err(format!("{} names no file", path.display()))
}

#[cfg(unix)]
fn not_followed(path: &Path) -> String {
    format!(
        "{} is a link and is not followed; remove it and run the command again",
        path.display()
    )
}

/// Gives the file or, with `dir`, the directory `path` (created when missing) to `uid` and
/// `gid` with mode 0755. The path is opened without following a link that another user than root
/// can have put on it and changed through the open descriptor, so nothing put in its place
/// meanwhile is changed instead; a file with a second name is refused, since that name may be
/// someone else's file.
#[cfg(unix)]
pub fn close_to(path: &Path, dir: bool, uid: u32, gid: u32) -> Result<(), String> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let (holder, name) = open_holder(path, dir)?;
    let failed = |e: std::io::Error| match link_at(&holder, &name) {
        Ok(Some(_)) => not_followed(path),
        _ => format!("{}: {e}", path.display()),
    };
    let opened = match dir {
        true => open_dir_at(&holder, &name, true),
        false => open_at(&holder, &name, libc::O_NONBLOCK),
    }
    .map_err(failed)?;
    let meta = opened.metadata().map_err(failed)?;
    if !dir && !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if !dir && meta.nlink() > 1 {
        return Err(format!(
            "{} has {} hard links; remove it and run the command again",
            path.display(),
            meta.nlink()
        ));
    }
    std::os::unix::fs::fchown(&opened, Some(uid), Some(gid)).map_err(failed)?;
    opened
        .set_permissions(std::fs::Permissions::from_mode(0o755))
        .map_err(failed)
}

/// Nothing to do here: the program directory is the administrators'.
#[cfg(not(unix))]
pub fn close_to(_path: &Path, _dir: bool, _uid: u32, _gid: u32) -> Result<(), String> {
    Ok(())
}

/// The facts of `path` itself (a link is not followed).
#[cfg(windows)]
pub fn facts(path: &Path) -> Result<Facts, String> {
    use std::os::windows::fs::MetadataExt;
    const REPARSE_POINT: u32 = 0x400;
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let link = meta.file_type().is_symlink() || meta.file_attributes() & REPARSE_POINT != 0;
    let security = lr_net::file_security(path).map_err(|e| e.to_string())?;
    let hard_links = if meta.is_dir() || link {
        1
    } else {
        u64::from(lr_net::hard_links(path).map_err(|e| e.to_string())?)
    };
    Ok(Facts {
        link,
        hard_links,
        owner: security.owner,
        writers: security.explicit_allowed,
    })
}

/// The facts of `path` itself (a link is not followed).
#[cfg(unix)]
pub fn facts(path: &Path) -> Result<Facts, String> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut writers = Vec::new();
    if meta.mode() & 0o020 != 0 {
        writers.push("group".to_string());
    }
    if meta.mode() & 0o002 != 0 {
        writers.push("others".to_string());
    }
    Ok(Facts {
        hard_links: if meta.is_dir() { 1 } else { meta.nlink() },
        link: meta.file_type().is_symlink(),
        owner: Some(meta.uid().to_string()),
        writers: Some(writers),
    })
}

/// Checks everything below `root` (not `root` itself); links are refused, never followed.
pub fn check_children(root: &Path, trusted: &[String]) -> Result<(), String> {
    let entries = std::fs::read_dir(root).map_err(|e| format!("{}: {e}", root.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| e.to_string())?.path();
        let f = facts(&path)?;
        judge(&path, &f, trusted)?;
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            check_children(&path, trusted)?;
        }
    }
    Ok(())
}

/// The principals that may control the service's files: Administrators and SYSTEM (Windows) or
/// root (Unix), the user running this (the administrator installing), and the service account
/// once it exists.
pub fn trusted_principals(account: &str) -> Vec<String> {
    let mut out: Vec<String> = if cfg!(windows) {
        vec!["S-1-5-32-544".into(), "S-1-5-18".into()]
    } else {
        vec!["0".into()]
    };
    out.extend(lr_net::current_os_principal().ok());
    out.extend(lr_net::account_principal(account).ok());
    out
}

/// `Ok` when `path` does not exist or can be trusted.
pub fn require_trusted(path: &Path, account: &str) -> Result<(), String> {
    if std::fs::symlink_metadata(path).is_err() {
        return Ok(());
    }
    judge(path, &facts(path)?, &trusted_principals(account))
}

/// Creates the service directory `path` with mode 0700 (its parents as needed). Only `path`
/// itself is created exclusively: one that appeared meanwhile is judged like an existing
/// directory instead of being taken over.
#[cfg(unix)]
pub fn create_service_leaf(path: &Path, trusted: &[String]) -> Result<(), String> {
    use std::os::unix::fs::DirBuilderExt;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    match std::fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            judge(path, &facts(path)?, trusted)
        }
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Checks and closes the service state directory `path`; a missing one is created already
/// closed (Windows: with the service's protected security descriptor, Unix: mode 0700).
/// Windows: an existing directory is checked and closed first, so nobody can add to it, then
/// everything below is checked (links and files with several hard links refused) and finally
/// reset to the directory's DACL and owner. Unix: the directory gets mode 0700 first, then
/// everything below is checked.
pub fn secure_service_dir(path: &Path, account: &str) -> Result<(), String> {
    let trusted = trusted_principals(account);
    let exists = std::fs::symlink_metadata(path).is_ok();
    if exists {
        judge(path, &facts(path)?, &trusted)?;
    }
    #[cfg(windows)]
    {
        let sid = lr_net::account_principal(account)
            .map_err(|e| format!("service account {account}: {e}"))?;
        if !exists {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            lr_net::create_service_dir(path, &sid).map_err(|e| e.to_string())?;
        }
        lr_net::lock_service_dir(path, &sid, false).map_err(|e| e.to_string())?;
        check_children(path, &trusted)?;
        lr_net::lock_service_dir(path, &sid, true).map_err(|e| e.to_string())
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !exists {
            create_service_leaf(path, &trusted)?;
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        check_children(path, &trusted)
    }
}
