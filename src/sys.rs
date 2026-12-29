//! Thin wrappers over file descriptors. Builtins write straight to fd 1
//! and fd 2 so redirections apply and nothing sits in a buffer across
//! `fork`.

use std::io;

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Writes all of `bytes` to `fd`, retrying on EINTR.
pub fn write_fd(fd: i32, bytes: &[u8]) -> io::Result<()> {
    let mut off = 0;
    while off < bytes.len() {
        let n = unsafe {
            libc::write(
                fd,
                bytes[off..].as_ptr() as *const libc::c_void,
                bytes.len() - off,
            )
        };
        if n < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        off += n as usize;
    }
    Ok(())
}

/// Writes to standard output. Returns false on a write error, which
/// builtins report as a nonzero status.
pub fn out(s: &str) -> bool {
    write_fd(1, &crate::shell::zstr_to_bytes(s)).is_ok()
}

/// Writes a line to standard error.
pub fn err_line(s: &str) {
    let mut bytes = crate::shell::zstr_to_bytes(s);
    bytes.push(b'\n');
    let _ = write_fd(2, &bytes);
}

/// Duplicates `fd` to the lowest free descriptor >= 10, close-on-exec.
pub fn dup_high(fd: i32) -> i32 {
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) }
}

pub fn set_cloexec(fd: i32) {
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
    }
}

/// A pipe whose ends are close-on-exec.
pub fn pipe_cloexec() -> io::Result<(i32, i32)> {
    let mut fds = [0; 2];
    // pipe2 sets close-on-exec atomically; pipe then fcntl leaves a
    // window where a concurrent fork+exec (a trap or completion running
    // a command) inherits the raw ends.
    #[cfg(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    {
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((fds[0], fds[1]))
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    )))]
    {
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        set_cloexec(fds[0]);
        set_cloexec(fds[1]);
        Ok((fds[0], fds[1]))
    }
}

pub fn close(fd: i32) {
    if fd >= 0 {
        unsafe {
            libc::close(fd);
        }
    }
}

/// Reads everything from `fd` until end of file. Deliberately unbounded: the caller is
/// command substitution, whose whole contract is "the command's
/// output, all of it", and zsh has no cap either. Capping or
/// truncating here would silently corrupt command output; the
/// bounded single-read case is `sysread -s`, which has its own cap
/// in zsystem.rs.
pub fn read_all(fd: i32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = unsafe { libc::read(fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len()) };
        if n < 0 {
            if errno() == libc::EINTR {
                continue;
            }
            break;
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    out
}

/// Reads one byte from `fd`. Ok(None) at end of file.
pub fn read_byte(fd: i32) -> io::Result<Option<u8>> {
    let mut b = 0u8;
    loop {
        let n = unsafe { libc::read(fd, &mut b as *mut u8 as *mut libc::c_void, 1) };
        if n < 0 {
            if errno() == libc::EINTR {
                if crate::trap::has_pending() {
                    return Err(io::Error::from_raw_os_error(libc::EINTR));
                }
                continue;
            }
            return Err(io::Error::last_os_error());
        }
        return Ok(if n == 0 { None } else { Some(b) });
    }
}

/// Reads input one line at a time without consuming bytes past the
/// newline, so commands run by the shell (such as `read`) see the rest of
/// the input. Seekable inputs are read in blocks and rewound.
pub struct LineReader {
    fd: i32,
    seekable: bool,
}

impl LineReader {
    pub fn new(fd: i32) -> Self {
        let seekable = unsafe { libc::lseek(fd, 0, libc::SEEK_CUR) } >= 0;
        LineReader { fd, seekable }
    }

    /// Whether the input is a file, not a pipe or a terminal.
    pub fn seekable(&self) -> bool {
        self.seekable
    }

    /// The next line including its newline, or None at end of input.
    pub fn read_line(&mut self) -> Option<String> {
        let mut bytes = Vec::new();
        if self.seekable {
            let mut buf = [0u8; 4096];
            loop {
                let n = unsafe {
                    libc::read(self.fd, buf.as_mut_ptr() as *mut libc::c_void, buf.len())
                };
                if n < 0 {
                    if errno() == libc::EINTR {
                        continue;
                    }
                    break;
                }
                if n == 0 {
                    break;
                }
                let n = n as usize;
                if let Some(pos) = buf[..n].iter().position(|&b| b == b'\n') {
                    bytes.extend_from_slice(&buf[..=pos]);
                    let back = (n - pos - 1) as libc::off_t;
                    if back > 0 {
                        unsafe {
                            libc::lseek(self.fd, -back, libc::SEEK_CUR);
                        }
                    }
                    break;
                }
                bytes.extend_from_slice(&buf[..n]);
            }
        } else {
            loop {
                match read_byte(self.fd) {
                    Ok(Some(b)) => {
                        bytes.push(b);
                        if b == b'\n' {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) if e.raw_os_error() == Some(libc::EINTR) => {
                        // A signal with a trap pending interrupted the
                        // read: run the trap and resume reading instead
                        // of mistaking the interruption for end of
                        // input. A trap that leaves the shell stops
                        // the read here.
                        crate::trap::run_pending();
                        if matches!(crate::exec::flow(), crate::types::Flow::Exit(_)) {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        if bytes.is_empty() {
            None
        } else {
            Some(crate::shell::bytes_to_zstr(&bytes))
        }
    }
}

/// Creates an unlinked temporary file holding `data`, positioned at the
/// start. Used for here-documents so large bodies cannot fill a pipe.
pub fn temp_file_with(data: &[u8]) -> io::Result<i32> {
    let dir = std::env::var("TMPDIR")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/tmp".to_string());
    let template = format!("{}/meowsh-hdXXXXXX", dir.trim_end_matches('/'));
    let mut buf: Vec<u8> = template.into_bytes();
    buf.push(0);
    let fd = unsafe { libc::mkstemp(buf.as_mut_ptr() as *mut libc::c_char) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // The fd backs a here-document or here-string: callers dup it onto a
    // descriptor for the command (dup2 clears close-on-exec there), but
    // held in the shell (for example by `exec 3<<EOF`) it must not leak
    // into every later child.
    set_cloexec(fd);
    unsafe {
        libc::unlink(buf.as_ptr() as *const libc::c_char);
    }
    if let Err(e) = write_fd(fd, data) {
        close(fd);
        return Err(e);
    }
    unsafe {
        libc::lseek(fd, 0, libc::SEEK_SET);
    }
    Ok(fd)
}

/// Runs `f` with standard error sent to /dev/null.
pub fn with_stderr_silenced<R>(f: impl FnOnce() -> R) -> R {
    struct RestoreStderr(i32);
    impl Drop for RestoreStderr {
        fn drop(&mut self) {
            if self.0 >= 0 {
                unsafe {
                    libc::dup2(self.0, 2);
                    libc::close(self.0);
                }
            }
        }
    }
    let saved = unsafe { libc::fcntl(2, libc::F_DUPFD_CLOEXEC, 10) };
    let _guard = RestoreStderr(saved);
    let null = std::fs::OpenOptions::new().write(true).open("/dev/null");
    if let Ok(n) = &null {
        use std::os::fd::AsRawFd;
        unsafe {
            libc::dup2(n.as_raw_fd(), 2);
        }
    }
    f()
}

// ---- libc calls ------------------------------------------------------------
//
// One safe function per libc call the shell makes, so the callers hold no
// `unsafe`. Each returns what the C function returns and leaves errno as
// the call set it, so `io::Error::last_os_error()` still works right
// after. The shell is single-threaded, which is what makes the calls that
// hand back static storage (getpwnam, setlocale, strerror, ttyname) sound.

use std::ffi::{CStr, CString};

/// One read(2): the byte count, 0 at end of file, or -1 with errno set.
pub fn read(fd: i32, buf: &mut [u8]) -> isize {
    // SAFETY: buf is valid for writes of buf.len() bytes.
    unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) }
}

/// One write(2): the byte count, or -1 with errno set.
pub fn write(fd: i32, buf: &[u8]) -> isize {
    // SAFETY: buf is valid for reads of buf.len() bytes.
    unsafe { libc::write(fd, buf.as_ptr().cast(), buf.len()) }
}

pub fn open(path: &CStr, flags: i32, mode: u32) -> i32 {
    // SAFETY: path is NUL-terminated.
    unsafe { libc::open(path.as_ptr(), flags, mode as libc::c_uint) }
}

pub fn dup(fd: i32) -> i32 {
    unsafe { libc::dup(fd) }
}

pub fn dup2(src: i32, dst: i32) -> i32 {
    unsafe { libc::dup2(src, dst) }
}

/// Duplicates `fd` to the lowest free descriptor >= 10 that stays open
/// across exec.
pub fn dup_high_inherit(fd: i32) -> i32 {
    unsafe { libc::fcntl(fd, libc::F_DUPFD, 10) }
}

/// Makes `fd` stay open across exec.
pub fn clear_cloexec(fd: i32) {
    unsafe {
        libc::fcntl(fd, libc::F_SETFD, 0);
    }
}

pub fn fd_is_open(fd: i32) -> bool {
    unsafe { libc::fcntl(fd, libc::F_GETFD) >= 0 }
}

pub fn set_nonblocking(fd: i32) {
    unsafe {
        let fl = libc::fcntl(fd, libc::F_GETFL);
        libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK);
    }
}

pub fn lseek(fd: i32, offset: i64, whence: i32) -> i64 {
    unsafe { libc::lseek(fd, offset as libc::off_t, whence) as i64 }
}

pub fn isatty(fd: i32) -> bool {
    unsafe { libc::isatty(fd) == 1 }
}

pub fn poll(fds: &mut [libc::pollfd], timeout: i32) -> i32 {
    // SAFETY: fds is valid for fds.len() entries.
    unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) }
}

/// The number of bytes waiting to be read on `fd`; 0 if it cannot be told.
pub fn pending_input(fd: i32) -> i32 {
    let mut n: libc::c_int = 0;
    // SAFETY: FIONREAD stores one int.
    unsafe {
        libc::ioctl(fd, libc::FIONREAD as _, &mut n);
    }
    n
}

pub fn winsize(fd: i32) -> Option<libc::winsize> {
    // SAFETY: winsize is plain integers, and TIOCGWINSZ fills one.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        (libc::ioctl(fd, libc::TIOCGWINSZ as _, &mut ws) == 0).then_some(ws)
    }
}

pub fn flock(fd: i32, op: i32) -> i32 {
    unsafe { libc::flock(fd, op) }
}

/// fcntl() with a record lock: `cmd` is F_SETLK, F_SETLKW or F_GETLK.
pub fn fcntl_lock(fd: i32, cmd: i32, lock: &mut libc::flock) -> i32 {
    // SAFETY: lock is a live flock, which is what these commands take.
    unsafe { libc::fcntl(fd, cmd, lock as *mut libc::flock) }
}

/// An all-zero flock, for the caller to fill in.
pub fn zeroed_flock() -> libc::flock {
    // SAFETY: flock is plain integers.
    unsafe { std::mem::zeroed() }
}

/// mkstemp() on a NUL-terminated template, which it rewrites in place.
pub fn mkstemp(template: &mut [u8]) -> i32 {
    if template.last() != Some(&0) {
        return -1;
    }
    // SAFETY: template is NUL-terminated and writable.
    unsafe { libc::mkstemp(template.as_mut_ptr().cast()) }
}

pub fn access(path: &CStr, mode: i32) -> bool {
    unsafe { libc::access(path.as_ptr(), mode) == 0 }
}

pub fn chdir(path: &CStr) -> i32 {
    unsafe { libc::chdir(path.as_ptr()) }
}

// ---- terminals ---------------------------------------------------------------

pub fn tcgetattr(fd: i32) -> Option<libc::termios> {
    // SAFETY: termios is plain integers, and tcgetattr fills one.
    unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        (libc::tcgetattr(fd, &mut t) == 0).then_some(t)
    }
}

pub fn tcsetattr(fd: i32, action: i32, t: &libc::termios) -> i32 {
    unsafe { libc::tcsetattr(fd, action, t) }
}

pub fn tcgetpgrp(fd: i32) -> i32 {
    unsafe { libc::tcgetpgrp(fd) }
}

pub fn tcsetpgrp(fd: i32, pgid: i32) -> i32 {
    unsafe { libc::tcsetpgrp(fd, pgid) }
}

/// The name the user logged in as on the controlling terminal.
pub fn getlogin() -> Option<String> {
    // SAFETY: a non-null result is a NUL-terminated string, copied here
    // before anything else can call getlogin().
    unsafe {
        let p = libc::getlogin();
        (!p.is_null())
            .then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
    }
}

pub fn ttyname(fd: i32) -> Option<String> {
    // SAFETY: a non-null result is a NUL-terminated string, copied here
    // before anything else can call ttyname().
    unsafe {
        let p = libc::ttyname(fd);
        (!p.is_null()).then(|| CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}

pub fn posix_openpt(flags: i32) -> i32 {
    unsafe { libc::posix_openpt(flags) }
}

pub fn grantpt(fd: i32) -> i32 {
    unsafe { libc::grantpt(fd) }
}

pub fn unlockpt(fd: i32) -> i32 {
    unsafe { libc::unlockpt(fd) }
}

/// The path of the slave side of the pty master `fd`.
pub fn ptsname(fd: i32) -> Option<CString> {
    #[cfg(target_os = "linux")]
    // SAFETY: ptsname_r writes a NUL-terminated name within buf.
    unsafe {
        let mut buf = [0 as libc::c_char; 128];
        (libc::ptsname_r(fd, buf.as_mut_ptr(), buf.len()) == 0)
            .then(|| CStr::from_ptr(buf.as_ptr()).to_owned())
    }
    #[cfg(not(target_os = "linux"))]
    // SAFETY: a non-null result is a NUL-terminated string, copied here.
    unsafe {
        let p = libc::ptsname(fd);
        (!p.is_null()).then(|| CStr::from_ptr(p).to_owned())
    }
}

/// Makes the terminal `fd` the controlling terminal of this session.
pub fn set_controlling_tty(fd: i32) -> i32 {
    unsafe { libc::ioctl(fd, libc::TIOCSCTTY as _, 0) }
}

// ---- processes ---------------------------------------------------------------

pub fn getppid() -> i32 {
    unsafe { libc::getppid() }
}

pub fn getpgrp() -> i32 {
    unsafe { libc::getpgrp() }
}

pub fn setpgid(pid: i32, pgid: i32) -> i32 {
    unsafe { libc::setpgid(pid, pgid) }
}

pub fn setsid() -> i32 {
    unsafe { libc::setsid() }
}

pub fn kill(pid: i32, sig: i32) -> i32 {
    unsafe { libc::kill(pid, sig) }
}

pub fn killpg(pgid: i32, sig: i32) -> i32 {
    unsafe { libc::killpg(pgid, sig) }
}

pub fn default_signal(sig: i32) {
    // SAFETY: setting a signal disposition to the default handler.
    unsafe {
        libc::signal(sig, libc::SIG_DFL);
    }
}

pub fn ignore_signal(sig: i32) {
    unsafe {
        libc::signal(sig, libc::SIG_IGN);
    }
}

/// waitpid(): what it returned, and the wait status it stored.
pub fn waitpid(pid: i32, flags: i32) -> (i32, i32) {
    let mut status = 0;
    // SAFETY: status is a live int.
    let r = unsafe { libc::waitpid(pid, &mut status, flags) };
    (r, status)
}

/// Ends the process at once: no atexit handlers, no buffers flushed.
pub fn exit_now(status: i32) -> ! {
    unsafe { libc::_exit(status) }
}

/// Sets the file mode creation mask and returns the previous one.
pub fn umask(mask: u32) -> u32 {
    unsafe { libc::umask(mask as libc::mode_t) as u32 }
}

pub fn getrusage(who: i32) -> libc::rusage {
    // SAFETY: rusage is plain integers, and getrusage fills one.
    unsafe {
        let mut r: libc::rusage = std::mem::zeroed();
        libc::getrusage(who, &mut r);
        r
    }
}

pub fn getrlimit(resource: i32) -> Option<libc::rlimit> {
    // SAFETY: rlimit is plain integers, and getrlimit fills one.
    unsafe {
        let mut lim: libc::rlimit = std::mem::zeroed();
        (libc::getrlimit(resource as _, &mut lim) == 0).then_some(lim)
    }
}

pub fn setrlimit(resource: i32, lim: &libc::rlimit) -> i32 {
    unsafe { libc::setrlimit(resource as _, lim) }
}

// ---- users and groups --------------------------------------------------------

pub fn getuid() -> u32 {
    unsafe { libc::getuid() }
}

pub fn geteuid() -> u32 {
    unsafe { libc::geteuid() }
}

pub fn getgid() -> u32 {
    unsafe { libc::getgid() }
}

pub fn getegid() -> u32 {
    unsafe { libc::getegid() }
}

/// Whether the real and effective ids differ: the mark of a setuid
/// or setgid start, which zsh treats as a privileged shell.
pub fn ids_differ(uid: u32, euid: u32, gid: u32, egid: u32) -> bool {
    uid != euid || gid != egid
}

/// True when this process was started setuid or setgid.
pub fn privileged_start() -> bool {
    ids_differ(getuid(), geteuid(), getgid(), getegid())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn setresgid_all(gid: u32) -> i32 {
    libc::setresgid(gid, gid, gid)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn setresuid_all(uid: u32) -> i32 {
    libc::setresuid(uid, uid, uid)
}

// zsh's fallback when setresgid()/setresuid() are unavailable (macOS).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
unsafe fn setresgid_all(gid: u32) -> i32 {
    libc::setregid(gid, gid)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
unsafe fn setresuid_all(uid: u32) -> i32 {
    libc::setreuid(uid, uid)
}

fn id_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Drops the privileged effective and saved ids to the real ones, as zsh
/// does when PRIVILEGED is unset. Errors are zsh's messages.
pub fn drop_privileges() -> Result<(), String> {
    let uid = getuid();
    let gid = getgid();
    let orig_euid = geteuid();
    let orig_egid = getegid();
    let mut failed: Option<String> = None;
    if unsafe { setresgid_all(gid) } != 0 {
        return Err(format!(
            "PRIVILEGED: can't drop privileges; failed to change group ID: {}",
            strerror(id_errno())
        ));
    }
    if orig_euid == 0 {
        match getpwuid(uid).and_then(|pw| pw.name) {
            Some(name) => match CString::new(name) {
                Ok(cname) => {
                    if initgroups(&cname, gid) != 0 {
                        return Err(format!(
                            "can't drop privileges; failed to set supplementary group list: {}",
                            strerror(id_errno())
                        ));
                    }
                }
                Err(_) => failed = Some("can't drop privileges; invalid user name".to_string()),
            },
            None => {
                failed = Some(format!(
                    "can't drop privileges; failed to get user information for uid {}: {}",
                    uid,
                    strerror(id_errno())
                ));
            }
        }
    } else if uid != 0 && (orig_euid != uid || orig_egid != getegid()) {
        failed = Some(format!(
            "PRIVILEGED: supplementary group list not changed due to lack of permissions: EUID={}",
            orig_euid
        ));
    }
    if unsafe { setresuid_all(uid) } != 0 {
        return Err(format!(
            "PRIVILEGED: can't drop privileges; failed to change user ID: {}",
            strerror(id_errno())
        ));
    }
    if uid != 0 && orig_egid != getegid() && (setgid(orig_egid) != -1 || setegid(orig_egid) != -1) {
        return Err("PRIVILEGED: can't drop privileges; was able to restore the egid".to_string());
    }
    if uid != 0 && orig_euid != geteuid() && (setuid(orig_euid) != -1 || seteuid(orig_euid) != -1) {
        return Err("PRIVILEGED: can't drop privileges; was able to restore the euid".to_string());
    }
    match failed {
        Some(m) => Err(m),
        None => Ok(()),
    }
}

pub fn setuid(id: u32) -> i32 {
    unsafe { libc::setuid(id) }
}

pub fn seteuid(id: u32) -> i32 {
    unsafe { libc::seteuid(id) }
}

pub fn setgid(id: u32) -> i32 {
    unsafe { libc::setgid(id) }
}

pub fn setegid(id: u32) -> i32 {
    unsafe { libc::setegid(id) }
}

/// Sets the supplementary groups to those of user `name`, and `gid`.
pub fn initgroups(name: &CStr, gid: u32) -> i32 {
    // SAFETY: name is NUL-terminated. The group is an int on macOS.
    unsafe { libc::initgroups(name.as_ptr(), gid as _) }
}

/// A password database entry. `name` and `dir` are None where the entry
/// has a null pointer.
pub struct Passwd {
    pub name: Option<Vec<u8>>,
    pub dir: Option<Vec<u8>>,
    pub uid: u32,
    pub gid: u32,
}

// SAFETY (caller): pw is null or points at a passwd whose strings are
// null or NUL-terminated.
unsafe fn passwd_from(pw: *const libc::passwd) -> Option<Passwd> {
    if pw.is_null() {
        return None;
    }
    let copy =
        |p: *const libc::c_char| (!p.is_null()).then(|| CStr::from_ptr(p).to_bytes().to_vec());
    Some(Passwd {
        name: copy((*pw).pw_name),
        dir: copy((*pw).pw_dir),
        uid: (*pw).pw_uid,
        gid: (*pw).pw_gid,
    })
}

pub fn getpwnam(name: &CStr) -> Option<Passwd> {
    // SAFETY: the entry is copied before anything else can overwrite it.
    unsafe { passwd_from(libc::getpwnam(name.as_ptr())) }
}

pub fn getpwuid(uid: u32) -> Option<Passwd> {
    // SAFETY: the entry is copied before anything else can overwrite it.
    unsafe { passwd_from(libc::getpwuid(uid)) }
}

/// Every entry in the password database.
pub fn passwd_entries() -> Vec<Passwd> {
    let mut out = Vec::new();
    // SAFETY: each entry is copied before the next getpwent().
    unsafe {
        libc::setpwent();
        while let Some(pw) = passwd_from(libc::getpwent()) {
            out.push(pw);
        }
        libc::endpwent();
    }
    out
}

/// The ID of the group called `name`.
pub fn group_gid(name: &CStr) -> Option<u32> {
    // SAFETY: a non-null result points at a live group entry.
    unsafe {
        let gr = libc::getgrnam(name.as_ptr());
        (!gr.is_null()).then(|| (*gr).gr_gid)
    }
}

/// The name of the group with ID `gid`.
pub fn group_name(gid: u32) -> Option<Vec<u8>> {
    // SAFETY: a non-null result points at a live group entry, whose name
    // is copied here.
    unsafe {
        let gr = libc::getgrgid(gid);
        (!gr.is_null() && !(*gr).gr_name.is_null())
            .then(|| CStr::from_ptr((*gr).gr_name).to_bytes().to_vec())
    }
}

// ---- files relative to a directory -------------------------------------------
//
// Each returns the errno on failure. `dirfd` is an open directory, or
// libc::AT_FDCWD for the current one.

fn at_result(r: i32) -> Result<(), i32> {
    if r == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

/// Opens the directory `name`, refusing a symbolic link.
pub fn open_dir_at(dirfd: i32, name: &CStr) -> Result<i32, i32> {
    let flags =
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_NOCTTY | libc::O_CLOEXEC;
    // SAFETY: name is NUL-terminated.
    let fd = unsafe { libc::openat(dirfd, name.as_ptr(), flags) };
    if fd < 0 {
        Err(errno())
    } else {
        Ok(fd)
    }
}

/// The mode of `name` itself, not of what a symbolic link points at.
pub fn lstat_mode_at(dirfd: i32, name: &CStr) -> Result<libc::mode_t, i32> {
    // SAFETY: stat is plain integers, and fstatat fills one.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        at_result(libc::fstatat(
            dirfd,
            name.as_ptr(),
            &mut st,
            libc::AT_SYMLINK_NOFOLLOW,
        ))?;
        Ok(st.st_mode)
    }
}

/// Removes `name`: a directory with `dir`, anything else without.
pub fn unlink_at(dirfd: i32, name: &CStr, dir: bool) -> Result<(), i32> {
    let flags = if dir { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: name is NUL-terminated.
    at_result(unsafe { libc::unlinkat(dirfd, name.as_ptr(), flags) })
}

pub fn chmod_at(dirfd: i32, name: &CStr, mode: u32) -> Result<(), i32> {
    // SAFETY: name is NUL-terminated.
    at_result(unsafe { libc::fchmodat(dirfd, name.as_ptr(), mode as libc::mode_t, 0) })
}

/// Changes the owner and group of `name`, or of the link itself with
/// `nofollow`. An id of u32::MAX is left as it is.
pub fn chown_at(dirfd: i32, name: &CStr, uid: u32, gid: u32, nofollow: bool) -> Result<(), i32> {
    let flags = if nofollow {
        libc::AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    // SAFETY: name is NUL-terminated.
    at_result(unsafe { libc::fchownat(dirfd, name.as_ptr(), uid, gid, flags) })
}

pub fn writable_at(dirfd: i32, name: &CStr) -> bool {
    // SAFETY: name is NUL-terminated.
    unsafe { libc::faccessat(dirfd, name.as_ptr(), libc::W_OK, 0) == 0 }
}

/// The names in the open directory `fd`, without `.` and `..`.
pub fn dir_names(fd: i32) -> Result<Vec<CString>, i32> {
    let copy = dup_high(fd);
    if copy < 0 {
        return Err(errno());
    }
    // SAFETY: fdopendir takes over `copy`, closed by closedir; each entry's
    // name is NUL-terminated and copied before the next readdir.
    unsafe {
        let dir = libc::fdopendir(copy);
        if dir.is_null() {
            let e = errno();
            libc::close(copy);
            return Err(e);
        }
        libc::rewinddir(dir);
        let mut names = Vec::new();
        loop {
            let ent = libc::readdir(dir);
            if ent.is_null() {
                break;
            }
            let name = CStr::from_ptr((*ent).d_name.as_ptr());
            if !matches!(name.to_bytes(), b"." | b"..") {
                names.push(name.to_owned());
            }
        }
        libc::closedir(dir);
        Ok(names)
    }
}

pub fn sync() {
    // SAFETY: sync takes nothing and cannot fail.
    unsafe { libc::sync() }
}

/// Accepts a connection on the listening Unix socket `fd`: the new
/// descriptor and the peer's path, empty for a socket with no name.
pub fn accept_unix(fd: i32) -> Result<(i32, Vec<u8>), i32> {
    // SAFETY: sockaddr_un is plain integers, and accept fills at most
    // the length given.
    unsafe {
        let mut addr: libc::sockaddr_un = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t;
        let new = libc::accept(fd, (&mut addr as *mut libc::sockaddr_un).cast(), &mut len);
        if new < 0 {
            return Err(errno());
        }
        let path = addr.sun_path.iter().map(|&c| c as u8);
        Ok((new, path.take_while(|&c| c != 0).collect()))
    }
}

/// Ends the sending side of the socket `fd`.
pub fn shutdown_write(fd: i32) -> Result<(), i32> {
    at_result(unsafe { libc::shutdown(fd, libc::SHUT_WR) })
}
// ---- locale, time and the rest ----------------------------------------------

/// The system's message for `errno`.
pub fn strerror(errno: i32) -> String {
    // SAFETY: a non-null result is a NUL-terminated string, copied here.
    unsafe {
        let p = libc::strerror(errno);
        if p.is_null() {
            return format!("error {}", errno);
        }
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

/// setlocale(): sets `category` to `name`, or only queries it when `name`
/// is None. The locale now in effect, or None if the call failed.
pub fn setlocale(category: i32, name: Option<&CStr>) -> Option<CString> {
    // SAFETY: a non-null result is a NUL-terminated string, copied here.
    unsafe {
        let p = libc::setlocale(category, name.map_or(std::ptr::null(), CStr::as_ptr));
        (!p.is_null()).then(|| CStr::from_ptr(p).to_owned())
    }
}

/// The character set of the current LC_CTYPE, such as "UTF-8".
pub fn codeset() -> String {
    // SAFETY: a non-null result is a NUL-terminated string, copied here.
    unsafe {
        let p = libc::nl_langinfo(libc::CODESET);
        if p.is_null() {
            String::new()
        } else {
            CStr::from_ptr(p).to_str().unwrap_or("").to_string()
        }
    }
}

pub fn strcoll(a: &CStr, b: &CStr) -> i32 {
    unsafe { libc::strcoll(a.as_ptr(), b.as_ptr()) }
}

// The libc crate does not declare tzset() or wcwidth().
extern "C" {
    #[link_name = "tzset"]
    fn c_tzset();
    #[link_name = "wcwidth"]
    fn c_wcwidth(c: libc::wchar_t) -> libc::c_int;
}

/// The columns the locale gives `c`: -1 when it has no width for it,
/// as for any non-ASCII character in a single-byte locale.
pub fn wcwidth(c: char) -> i32 {
    // SAFETY: wcwidth() only reads the locale's tables.
    unsafe { c_wcwidth(c as libc::wchar_t) }
}

pub fn tzset() {
    unsafe { c_tzset() }
}

/// An all-zero broken-down time, for the caller to fill in.
pub fn zeroed_tm() -> libc::tm {
    // SAFETY: tm is integers and a zone-name pointer, for which null is
    // a valid value.
    unsafe { std::mem::zeroed() }
}

pub fn localtime(t: i64) -> Option<libc::tm> {
    // The platform's time_t, which libc no longer lets 32-bit musl name.
    let t = t as _;
    let mut tm = zeroed_tm();
    // SAFETY: both pointers refer to live locals.
    (!unsafe { libc::localtime_r(&t, &mut tm) }.is_null()).then_some(tm)
}

pub fn gmtime(t: i64) -> Option<libc::tm> {
    let t = t as _;
    let mut tm = zeroed_tm();
    // SAFETY: both pointers refer to live locals.
    (!unsafe { libc::gmtime_r(&t, &mut tm) }.is_null()).then_some(tm)
}

pub fn mktime(tm: &mut libc::tm) -> i64 {
    unsafe { libc::mktime(tm) as i64 }
}

/// strftime() into `buf`: the number of bytes written, not counting the
/// NUL, or 0 if the result did not fit.
pub fn strftime(buf: &mut [u8], fmt: &CStr, tm: &libc::tm) -> usize {
    // SAFETY: buf is valid for buf.len() bytes and fmt is NUL-terminated.
    unsafe { libc::strftime(buf.as_mut_ptr().cast(), buf.len(), fmt.as_ptr(), tm) }
}

/// strptime(): the number of bytes of `input` it consumed, or None if
/// the input did not match `fmt`.
pub fn strptime(input: &CStr, fmt: &CStr, tm: &mut libc::tm) -> Option<usize> {
    // SAFETY: both strings are NUL-terminated, and a non-null result
    // points into `input`.
    unsafe {
        let end = libc::strptime(input.as_ptr(), fmt.as_ptr(), tm);
        (!end.is_null()).then(|| end.offset_from(input.as_ptr()) as usize)
    }
}

/// The host name, or an empty string if it cannot be read.
pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes within buf; the last byte stays NUL.
    if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) } != 0 {
        return String::new();
    }
    CStr::from_bytes_until_nul(&buf)
        .map(|c| c.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Four bytes from the system's random source.
pub fn random_u32() -> u32 {
    let mut b = [0u8; 4];
    #[cfg(target_os = "linux")]
    {
        // getrandom may return short counts or EINTR, and its result is
        // $SRANDOM's whole entropy: loop until the buffer is full rather
        // than silently returning zeros when the call fails (a seccomp
        // sandbox, for one, makes it fail with ENOSYS).
        let mut filled = 0;
        while filled < b.len() {
            // SAFETY: the slice from `filled` on is valid writable memory.
            let n =
                unsafe { libc::getrandom(b[filled..].as_mut_ptr().cast(), b.len() - filled, 0) };
            if n > 0 {
                filled += n as usize;
            } else if n < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            } else {
                break;
            }
        }
        if filled < b.len() {
            // Fall back to /dev/urandom, and only if that fails too mix
            // the clock and pid in: never return the all-zero buffer a
            // failed getrandom leaves behind.
            use std::io::Read;
            let from_urandom = std::fs::File::open("/dev/urandom")
                .and_then(|mut f| f.read_exact(&mut b[filled..]))
                .is_ok();
            if !from_urandom {
                let seed = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos() as u64)
                    .unwrap_or(0)
                    ^ (u64::from(std::process::id()) << 32)
                    ^ 0x9e37_79b9_7f4a_7c15;
                b = (seed as u32).to_ne_bytes();
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    unsafe {
        // SAFETY: b is valid for four bytes.
        libc::arc4random_buf(b.as_mut_ptr().cast(), 4);
    }
    u32::from_ne_bytes(b)
}

pub fn rand() -> i32 {
    unsafe { libc::rand() }
}

pub fn seed48(seed: &mut [u16; 3]) {
    // SAFETY: seed48 reads three shorts.
    unsafe {
        libc::seed48(seed.as_mut_ptr());
    }
}

pub fn erand48(seed: &mut [u16; 3]) -> f64 {
    // SAFETY: erand48 reads and updates three shorts.
    unsafe { libc::erand48(seed.as_mut_ptr()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drop_privileges_is_a_no_op_for_an_unprivileged_shell() {
        let before = (getuid(), geteuid(), getgid(), getegid());
        if ids_differ(before.0, before.1, before.2, before.3) {
            return;
        }
        assert!(drop_privileges().is_ok());
        assert_eq!(before, (getuid(), geteuid(), getgid(), getegid()));
    }

    #[test]
    fn ids_differ_only_when_an_id_actually_differs() {
        assert!(!ids_differ(1000, 1000, 1000, 1000));
        assert!(ids_differ(1000, 0, 1000, 1000));
        assert!(ids_differ(1000, 1000, 1000, 0));
        assert!(!privileged_start() || ids_differ(getuid(), geteuid(), getgid(), getegid()));
    }

    #[test]
    fn line_reader_leaves_rest_of_seekable_input() {
        let fd = temp_file_with(b"one\ntwo\nthree").unwrap();
        let mut r = LineReader::new(fd);
        assert_eq!(r.read_line().as_deref(), Some("one\n"));
        let rest = String::from_utf8(read_all(fd)).unwrap();
        assert_eq!(rest, "two\nthree");
        close(fd);
    }

    #[test]
    fn line_reader_reads_pipe_bytewise() {
        let (r, w) = pipe_cloexec().unwrap();
        write_fd(w, b"a\nb\n").unwrap();
        close(w);
        let mut lr = LineReader::new(r);
        assert_eq!(lr.read_line().as_deref(), Some("a\n"));
        assert_eq!(String::from_utf8(read_all(r)).unwrap(), "b\n");
        close(r);
    }
}
