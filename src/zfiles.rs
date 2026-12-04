//! zsh/files: `mkdir`, `rm`, `mv` and the rest as builtins, each also
//! under a `zf_` name (`Src/Modules/files.c`).

use std::ffi::{CStr, CString, OsString};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

use crate::shell::{builtin_err, bytes_to_zstr, nice_str, zstr_to_bytes};
use crate::sys;
use crate::zsystem::{errmsg, parse_ops, Ops};

const CWD: i32 = libc::AT_FDCWD;

fn code(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(0)
}

// A path as the system takes it; like C, it ends at a NUL.
fn path_bytes(s: &str) -> Vec<u8> {
    let mut b = zstr_to_bytes(s);
    if let Some(n) = b.iter().position(|&c| c == 0) {
        b.truncate(n);
    }
    b
}

fn os(s: &str) -> OsString {
    OsString::from_vec(path_bytes(s))
}

fn cstr(bytes: &[u8]) -> CString {
    CString::new(bytes).unwrap_or_default()
}

fn is_dir(mode: libc::mode_t) -> bool {
    mode & libc::S_IFMT == libc::S_IFDIR
}

fn is_link(mode: libc::mode_t) -> bool {
    mode & libc::S_IFMT == libc::S_IFLNK
}

// Asks on stderr and reads a line: true for an answer starting with y.
fn ask(name: &str, question: &str) -> bool {
    let text = format!("{}: {}", nice_str(name), question);
    let _ = sys::write_fd(2, &zstr_to_bytes(&text));
    let next = || sys::read_byte(0).ok().flatten();
    let first = next();
    let mut c = first;
    while c.is_some_and(|b| b != b'\n') {
        c = next();
    }
    matches!(first, Some(b'y' | b'Y'))
}

pub const NAMES: &[&str] = &[
    "chgrp", "chmod", "chown", "ln", "mkdir", "mv", "rm", "rmdir", "sync",
];

/// Whether `name` is one of the module's builtins, under either name.
pub fn is_name(name: &str) -> bool {
    NAMES.contains(&name.strip_prefix("zf_").unwrap_or(name))
}

pub fn builtin_files(words: &[String]) -> i32 {
    let name = words[0].as_str();
    let cmd = name.strip_prefix("zf_").unwrap_or(name);
    let (spec, min) = match cmd {
        "chgrp" | "chown" => ("hRs", 2),
        "chmod" => ("Rs", 2),
        "ln" => ("dfhins", 1),
        "mkdir" => ("pm:", 1),
        "mv" => ("fi", 2),
        "rm" => ("dfiRrs", 1),
        // These two take no options: every word is an argument.
        "rmdir" if words.len() > 1 => return bin_rmdir(name, &words[1..]),
        "rmdir" => {
            builtin_err(name, "not enough arguments");
            return 1;
        }
        _ if words.len() > 1 => {
            builtin_err(name, "too many arguments");
            return 1;
        }
        _ => {
            sys::sync();
            return 0;
        }
    };
    let Some((ops, args)) = parse_ops(words, spec, min, usize::MAX) else {
        return 1;
    };
    match cmd {
        "chgrp" => bin_chown(name, &ops, args, true),
        "chown" => bin_chown(name, &ops, args, false),
        "chmod" => bin_chmod(name, &ops, args),
        "ln" => bin_ln(name, &ops, args, false),
        "mv" => bin_ln(name, &ops, args, true),
        "mkdir" => bin_mkdir(name, &ops, args),
        _ => bin_rm(name, &ops, args),
    }
}

fn bin_mkdir(name: &str, ops: &Ops, args: &[String]) -> i32 {
    let oumask = sys::umask(0);
    sys::umask(oumask);
    let mut mode = 0o777 & !oumask;
    if let Some(m) = ops.arg('m') {
        match u32::from_str_radix(m, 8) {
            Ok(v) => mode = v,
            Err(_) => {
                builtin_err(name, &format!("invalid mode `{}'", m));
                return 1;
            }
        }
    }
    let mut err = 0;
    for arg in args {
        let mut path = arg.as_str();
        while path.len() > 1 && path.ends_with('/') {
            path = &path[..path.len() - 1];
        }
        if !ops.isset('p') {
            err |= domkdir(name, path, mode, false);
            continue;
        }
        // Each leading directory in turn, writable and searchable by
        // the owner whatever the mode asked for.
        let b = path.as_bytes();
        let mut i = 0;
        loop {
            while i < b.len() && b[i] == b'/' {
                i += 1;
            }
            while i < b.len() && b[i] != b'/' {
                i += 1;
            }
            if i >= b.len() {
                err |= domkdir(name, path, mode, true);
                break;
            }
            if domkdir(name, &path[..i], mode | 0o300, true) != 0 {
                err = 1;
                break;
            }
        }
    }
    err
}

fn domkdir(name: &str, path: &str, mode: u32, parents: bool) -> i32 {
    let target = os(path);
    let mut err = 0;
    for _ in 0..8 {
        let oumask = sys::umask(0);
        let made = std::fs::DirBuilder::new().mode(mode).create(&target);
        sys::umask(oumask);
        match made {
            Ok(()) => return 0,
            Err(e) => err = code(&e),
        }
        if !parents || err != libc::EEXIST {
            break;
        }
        match std::fs::metadata(&target) {
            // Removed since the attempt: try again.
            Err(e) if code(&e) == libc::ENOENT => continue,
            Err(e) => {
                err = code(&e);
                break;
            }
            Ok(m) if m.is_dir() => return 0,
            Ok(_) => break,
        }
    }
    builtin_err(
        name,
        &format!("cannot make directory `{}': {}", path, errmsg(err)),
    );
    1
}

fn bin_rmdir(name: &str, args: &[String]) -> i32 {
    let mut err = 0;
    for arg in args {
        if let Err(e) = std::fs::remove_dir(os(arg)) {
            builtin_err(
                name,
                &format!("cannot remove directory `{}': {}", arg, errmsg(code(&e))),
            );
            err = 1;
        }
    }
    err
}

#[derive(Clone, Copy)]
enum Move {
    Rename,
    Symlink,
    Link,
}

#[derive(Clone, Copy, Default)]
struct MoveFlags {
    nodirs: bool,
    force: bool,
    interactive: bool,
    ask_unwritable: bool,
    atomic: bool,
    nochase: bool,
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn bin_ln(name: &str, ops: &Ops, args: &[String], mv: bool) -> i32 {
    let mut flags = MoveFlags::default();
    let how = if mv {
        flags.ask_unwritable = !ops.isset('f');
        flags.atomic = true;
        Move::Rename
    } else {
        flags.force = ops.isset('f');
        flags.nochase = ops.isset('h') || ops.isset('n');
        if ops.isset('s') {
            Move::Symlink
        } else {
            flags.nodirs = !ops.isset('d');
            Move::Link
        }
    };
    flags.interactive = ops.isset('i') && !ops.isset('f');
    let warn = |arg: &str, e: i32| builtin_err(name, &format!("{}: {}", arg, errmsg(e)));

    let last = &args[args.len() - 1];
    if args.len() > 1 && std::fs::metadata(os(last)).is_ok_and(|m| m.is_dir()) {
        let mut into = true;
        // `ln -h` onto a link to a directory replaces the link (with
        // -f) and does not look inside the directory.
        if flags.nochase
            && std::fs::symlink_metadata(os(last)).is_ok_and(|m| m.file_type().is_symlink())
        {
            if args.len() > 2 {
                warn(last, libc::ENOTDIR);
                return 1;
            }
            if !flags.force {
                warn(last, libc::EEXIST);
                return 1;
            }
            let _ = std::fs::remove_file(os(last));
            into = false;
        }
        if into {
            let mut err = 0;
            for src in &args[..args.len() - 1] {
                let dst = format!("{}/{}", last, basename(src));
                err |= domove(name, how, src, &dst, flags);
            }
            return err;
        }
    }
    if args.len() > 2 {
        builtin_err(name, "last of many arguments must be a directory");
        return 1;
    }
    let dst = match args.get(1) {
        Some(d) => d.as_str(),
        None => basename(&args[0]),
    };
    domove(name, how, &args[0], dst, flags)
}

fn domove(name: &str, how: Move, p: &str, q: &str, flags: MoveFlags) -> i32 {
    let (src, dst) = (os(p), os(q));
    if flags.nodirs {
        let e = match std::fs::symlink_metadata(&src) {
            Err(e) => Some(code(&e)),
            Ok(m) if m.is_dir() => Some(libc::EISDIR),
            Ok(_) => None,
        };
        if let Some(e) = e {
            builtin_err(name, &format!("{}: {}", p, errmsg(e)));
            return 1;
        }
    }
    if let Ok(m) = std::fs::symlink_metadata(&dst) {
        let mut replace = flags.force;
        if m.is_dir() {
            builtin_err(name, &format!("{}: cannot overwrite directory", q));
            return 1;
        } else if flags.interactive {
            if !ask(name, &format!("replace `{}'? ", nice_str(q))) {
                return 0;
            }
            replace = true;
        } else if flags.ask_unwritable
            && !m.file_type().is_symlink()
            && !sys::access(&cstr(&path_bytes(q)), libc::W_OK)
        {
            let question = format!(
                "replace `{}', overriding mode {:04o}? ",
                nice_str(q),
                m.mode() & 0o7777
            );
            if !ask(name, &question) {
                return 0;
            }
            replace = true;
        }
        if replace && !flags.atomic {
            let _ = std::fs::remove_file(&dst);
        }
    }
    let moved = match how {
        Move::Rename => std::fs::rename(&src, &dst),
        Move::Symlink => std::os::unix::fs::symlink(&src, &dst),
        Move::Link => std::fs::hard_link(&src, &dst),
    };
    let Err(e) = moved else {
        return 0;
    };
    // A source that exists puts a missing-file error on the target.
    let at_target = code(&e) == libc::ENOENT && std::fs::symlink_metadata(&src).is_ok();
    builtin_err(
        name,
        &format!("`{}': {}", if at_target { q } else { p }, errmsg(code(&e))),
    );
    1
}

enum Op {
    Rm {
        force: bool,
        interact: bool,
        unlinkdir: bool,
    },
    Chmod(u32),
    Chown {
        uid: u32,
        gid: u32,
        nofollow: bool,
    },
}

// One command applied to each argument, and with `recurse` to
// everything under a directory. Files are reached through their open
// parent directory, never by a path that could be swapped for a link
// on the way down.
struct Walk<'a> {
    name: &'a str,
    quiet: bool,
    recurse: bool,
    op: Op,
}

impl Walk<'_> {
    fn warn(&self, arg: &str, e: i32) -> i32 {
        builtin_err(self.name, &format!("{}: {}", arg, errmsg(e)));
        1
    }

    // With `safe` (-s) no symbolic link is followed on the way to an
    // argument either.
    fn run(&self, args: &[String], safe: bool) -> i32 {
        let mut err = 0;
        for arg in args {
            if crate::trap::has_pending() {
                break;
            }
            let path = path_bytes(arg);
            let mut end = path.len();
            while end > 1 && path[end - 1] == b'/' {
                end -= 1;
            }
            let slash = path[..end].iter().rposition(|&b| b == b'/');
            match slash.filter(|&at| safe && at + 1 < end) {
                Some(at) => match open_dirs(&path[..at.max(1)]) {
                    Ok(fd) => {
                        err |= self.one(fd, &cstr(&path[at + 1..end]), arg);
                        sys::close(fd);
                    }
                    Err(e) => {
                        if !self.quiet {
                            self.warn(arg, e);
                        }
                        err = 1;
                    }
                },
                None => err |= self.one(CWD, &cstr(&path), arg),
            }
        }
        err
    }

    fn one(&self, dirfd: i32, file: &CStr, arg: &str) -> i32 {
        let mut mode = None;
        if self.recurse {
            if let Ok(m) = sys::lstat_mode_at(dirfd, file) {
                if is_dir(m) {
                    return self.directory(dirfd, file, arg);
                }
                mode = Some(m);
            }
        }
        self.leaf(dirfd, file, arg, mode)
    }

    fn directory(&self, dirfd: i32, file: &CStr, arg: &str) -> i32 {
        let mut err = match self.op {
            Op::Rm { .. } => 0,
            _ => self.leaf(dirfd, file, arg, None),
        };
        let fd = match sys::open_dir_at(dirfd, file) {
            Ok(fd) => fd,
            Err(e) => {
                if !self.quiet {
                    self.warn(arg, e);
                }
                return 1;
            }
        };
        match sys::dir_names(fd) {
            Ok(names) => {
                for n in names {
                    if crate::trap::has_pending() {
                        break;
                    }
                    let inner = format!("{}/{}", arg, bytes_to_zstr(n.to_bytes()));
                    err |= self.one(fd, &n, &inner);
                }
            }
            Err(e) => {
                if !self.quiet {
                    self.warn(arg, e);
                }
                err = 1;
            }
        }
        sys::close(fd);
        if let Op::Rm {
            force, interact, ..
        } = self.op
        {
            if interact && !ask(self.name, &format!("remove `{}'? ", nice_str(arg))) {
                return err;
            }
            if let Err(e) = sys::unlink_at(dirfd, file, true) {
                if !force {
                    err |= self.warn(arg, e);
                }
            }
        }
        err
    }

    fn leaf(&self, dirfd: i32, file: &CStr, arg: &str, mode: Option<libc::mode_t>) -> i32 {
        let done = match self.op {
            Op::Chmod(mode) => sys::chmod_at(dirfd, file, mode),
            Op::Chown { uid, gid, nofollow } => sys::chown_at(dirfd, file, uid, gid, nofollow),
            Op::Rm {
                force,
                interact,
                unlinkdir,
            } => {
                let mode = match mode {
                    Some(m) => Some(m),
                    None if unlinkdir && force => None,
                    None => sys::lstat_mode_at(dirfd, file).ok(),
                };
                if let Some(m) = mode.filter(|_| !(unlinkdir && force)) {
                    if !unlinkdir && is_dir(m) {
                        return if force {
                            0
                        } else {
                            self.warn(arg, libc::EISDIR)
                        };
                    }
                    let asked = if interact {
                        Some(format!("remove `{}'? ", nice_str(arg)))
                    } else if !force && !is_link(m) && !sys::writable_at(dirfd, file) {
                        Some(format!(
                            "remove `{}', overriding mode {:04o}? ",
                            nice_str(arg),
                            m & 0o7777
                        ))
                    } else {
                        None
                    };
                    if asked.is_some_and(|q| !ask(self.name, &q)) {
                        return 0;
                    }
                }
                match sys::unlink_at(dirfd, file, false) {
                    Err(_) if force => Ok(()),
                    r => r,
                }
            }
        };
        match done {
            Ok(()) => 0,
            Err(e) => self.warn(arg, e),
        }
    }
}

// Opens the directory `path` one component at a time, so that a
// symbolic link anywhere in it is refused.
fn open_dirs(path: &[u8]) -> Result<i32, i32> {
    let start = if path.starts_with(b"/") { c"/" } else { c"." };
    let mut fd = sys::open_dir_at(CWD, start)?;
    for part in path.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
        let next = sys::open_dir_at(fd, &cstr(part));
        sys::close(fd);
        fd = next?;
    }
    Ok(fd)
}

fn bin_rm(name: &str, ops: &Ops, args: &[String]) -> i32 {
    let force = ops.isset('f');
    let walk = Walk {
        name,
        quiet: force,
        recurse: !ops.isset('d') && (ops.isset('R') || ops.isset('r')),
        op: Op::Rm {
            force,
            interact: ops.isset('i') && !force,
            unlinkdir: ops.isset('d'),
        },
    };
    let err = walk.run(args, ops.isset('s'));
    if force {
        0
    } else {
        err
    }
}

fn bin_chmod(name: &str, ops: &Ops, args: &[String]) -> i32 {
    let Ok(mode) = u32::from_str_radix(&args[0], 8) else {
        builtin_err(name, &format!("invalid mode `{}'", args[0]));
        return 1;
    };
    let walk = Walk {
        name,
        quiet: false,
        recurse: ops.isset('R'),
        op: Op::Chmod(mode),
    };
    walk.run(&args[1..], ops.isset('s'))
}

// A user or group given by number.
fn numeric(s: &str) -> Option<u32> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

// The ids `[user][:group]` names (a `.` also separates them), with
// u32::MAX for one to leave alone. `user:` takes the user's own group.
fn owner_spec(name: &str, spec: &str, group_only: bool) -> Option<(u32, u32)> {
    const KEEP: u32 = u32::MAX;
    let group_id = |g: &str| {
        let id = sys::group_gid(&cstr(&path_bytes(g))).or_else(|| numeric(g));
        if id.is_none() {
            builtin_err(name, &format!("{}: no such group", g));
        }
        id
    };
    if group_only {
        return Some((KEEP, group_id(spec)?));
    }
    let sep = spec.find(':').or_else(|| spec.find('.'));
    let (user, group) = match sep {
        Some(at) => (&spec[..at], Some(&spec[at + 1..])),
        None => (spec, None),
    };
    if sep == Some(0) {
        return Some((KEEP, group_id(group.unwrap_or(""))?));
    }
    let no_user = || builtin_err(name, &format!("{}: no such user", user));
    let pw = sys::getpwnam(&cstr(&path_bytes(user)));
    let Some(uid) = pw.as_ref().map(|p| p.uid).or_else(|| numeric(user)) else {
        no_user();
        return None;
    };
    let gid = match group {
        None | Some(":") => KEEP,
        Some("") => match pw.or_else(|| sys::getpwuid(uid)) {
            Some(p) => p.gid,
            None => {
                no_user();
                return None;
            }
        },
        Some(g) => group_id(g)?,
    };
    Some((uid, gid))
}

fn bin_chown(name: &str, ops: &Ops, args: &[String], group_only: bool) -> i32 {
    let Some((uid, gid)) = owner_spec(name, &args[0], group_only) else {
        return 1;
    };
    let walk = Walk {
        name,
        quiet: false,
        recurse: ops.isset('R'),
        op: Op::Chown {
            uid,
            gid,
            nofollow: ops.isset('h'),
        },
    };
    walk.run(&args[1..], ops.isset('s'))
}
