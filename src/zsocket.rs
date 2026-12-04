//! zsh/net/socket: `zsocket`, for Unix domain sockets
//! (`Src/Modules/socket.c`).

use std::ffi::OsStr;
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{SocketAddr, UnixListener, UnixStream};

use crate::shell::zstr_to_bytes;
use crate::shell::{array_set, builtin_err, bytes_to_zstr, nice_str, shell_err, var_set};
use crate::sys;
use crate::types::Flow;
use crate::zsystem::{errmsg, movefd, parse_ops, redup, setiparam};

// A name starting with a NUL is an abstract one, outside the filesystem.
fn address(name: &[u8]) -> std::io::Result<SocketAddr> {
    #[cfg(target_os = "linux")]
    if let Some(rest) = name.strip_prefix(b"\0") {
        use std::os::linux::net::SocketAddrExt;
        return SocketAddr::from_abstract_name(rest);
    }
    SocketAddr::from_pathname(OsStr::from_bytes(name))
}

// The name as the kernel has it, which for an empty one is the abstract
// name it chose.
fn bound_name(listener: &UnixListener, given: &[u8]) -> Vec<u8> {
    #[cfg(target_os = "linux")]
    if given.is_empty() {
        use std::os::linux::net::SocketAddrExt;
        let addr = listener.local_addr().ok();
        if let Some(name) = addr.as_ref().and_then(|a| a.as_abstract_name()) {
            return [b"\0", name].concat();
        }
    }
    let _ = listener;
    given.to_vec()
}

fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, digits) = match s.strip_prefix('-') {
        Some(d) => (true, d),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let n = digits
        .bytes()
        .take_while(u8::is_ascii_digit)
        .fold(0i32, |n, b| {
            n.wrapping_mul(10).wrapping_add(i32::from(b - b'0'))
        });
    if neg {
        n.wrapping_neg()
    } else {
        n
    }
}

fn code(e: &std::io::Error) -> i32 {
    e.raw_os_error().unwrap_or(0)
}

// Puts a new socket where it was asked for (-d), or else out of the way
// of the descriptors a script numbers itself. Either way a command the
// shell runs inherits it.
fn place(nam: &str, fd: i32, target: i32) -> Option<i32> {
    sys::clear_cloexec(fd);
    if target != 0 {
        let moved = redup(fd, target);
        if moved == -1 {
            let e = std::io::Error::last_os_error();
            builtin_err(
                nam,
                &format!(
                    "could not duplicate socket fd to {}: {}",
                    target,
                    errmsg(code(&e))
                ),
            );
            return None;
        }
        return Some(moved);
    }
    let moved = movefd(fd);
    if moved == -1 {
        let e = std::io::Error::last_os_error();
        builtin_err(
            nam,
            &format!("could not move socket fd {}: {}", fd, errmsg(code(&e))),
        );
        return None;
    }
    Some(moved)
}

fn too_long(nam: &str, name: &[u8]) -> bool {
    let room = std::mem::size_of::<libc::sockaddr_un>()
        - std::mem::offset_of!(libc::sockaddr_un, sun_path)
        - usize::from(name.first() != Some(&0));
    if name.len() > room {
        builtin_err(
            nam,
            &format!("socket path too long: {} > {}", name.len(), room),
        );
    }
    name.len() > room
}

pub fn builtin_zsocket(words: &[String]) -> i32 {
    let nam = words[0].as_str();
    let Some((ops, args)) = parse_ops(words, "ad:lstv", 0, 3) else {
        return 1;
    };
    let verbose = ops.isset('v');
    let mut target = 0;
    if let Some(d) = ops.arg('d') {
        target = atoi(d);
        if target == 0 {
            builtin_err(nam, &format!("{} is an invalid argument to -d", d));
            return 1;
        }
        if sys::fd_is_open(target) {
            builtin_err(
                nam,
                &format!("file descriptor {} is in use by the shell", target),
            );
            return 1;
        }
    }
    let arg = args.first();

    if ops.isset('l') {
        let Some(arg) = arg else {
            builtin_err(nam, "-l requires an argument");
            return 1;
        };
        let name = zstr_to_bytes(arg);
        if too_long(nam, &name) {
            return 1;
        }
        let listener = match address(&name).and_then(|a| UnixListener::bind_addr(&a)) {
            Ok(l) => l,
            Err(e) => {
                builtin_err(
                    nam,
                    &format!("could not bind to {}: {}", arg, errmsg(code(&e))),
                );
                return 1;
            }
        };
        let name = bound_name(&listener, &name);
        let Some(fd) = place(nam, listener.into_raw_fd(), target) else {
            return 1;
        };
        var_set("REPLY", &fd.to_string(), false);
        array_set("reply", vec![fd.to_string(), bytes_to_zstr(&name)]);
        if verbose {
            let (kind, shown) = match name.strip_prefix(b"\0") {
                Some(rest) => ("abstract:", rest),
                None => ("", &name[..]),
            };
            sys::out(&format!(
                "{}{} listener is on fd {}\n",
                kind,
                nice_str(&bytes_to_zstr(shown)),
                fd
            ));
        }
        return 0;
    }

    if ops.isset('a') {
        let Some(arg) = arg else {
            builtin_err(nam, "-a requires an argument");
            return 1;
        };
        let lfd = atoi(arg);
        if lfd == 0 {
            builtin_err(nam, "invalid numerical argument");
            return 1;
        }
        // -t: only if a connection is already waiting.
        if ops.isset('t') {
            let mut pfd = [libc::pollfd {
                fd: lfd,
                events: libc::POLLIN,
                revents: 0,
            }];
            match sys::poll(&mut pfd, 0) {
                0 => return 1,
                -1 => {
                    let e = std::io::Error::last_os_error();
                    builtin_err(nam, &format!("poll error: {}", errmsg(code(&e))));
                    return 1;
                }
                _ => {}
            }
        }
        let accepted = loop {
            match sys::accept_unix(lfd) {
                Err(libc::EINTR) => {
                    if crate::trap::has_pending() {
                        crate::trap::run_pending();
                    }
                    if !matches!(crate::exec::flow(), Flow::None) {
                        break Err(libc::EINTR);
                    }
                }
                r => break r,
            }
        };
        let (rfd, peer) = match accepted {
            Ok(r) => r,
            Err(e) => {
                builtin_err(nam, &format!("could not accept connection: {}", errmsg(e)));
                return 1;
            }
        };
        let Some(fd) = place(nam, rfd, target) else {
            return 1;
        };
        setiparam("REPLY", i64::from(fd));
        if verbose {
            sys::out(&format!(
                "new connection from {} is on fd {}\n",
                bytes_to_zstr(&peer),
                fd
            ));
        }
        return 0;
    }

    if ops.isset('s') {
        let Some(arg) = arg else {
            builtin_err(nam, "-s requires an argument");
            return 1;
        };
        if let Err(e) = sys::shutdown_write(atoi(arg)) {
            shell_err(&format!("shutdown failed: {}", errmsg(e)));
        }
        return 0;
    }

    let Some(arg) = arg else {
        builtin_err(nam, "zsocket requires an argument");
        return 1;
    };
    let name = zstr_to_bytes(arg);
    if too_long(nam, &name) {
        return 1;
    }
    let stream = match address(&name).and_then(|a| UnixStream::connect_addr(&a)) {
        Ok(s) => s,
        Err(e) => {
            builtin_err(nam, &format!("connection failed: {}", errmsg(code(&e))));
            return 1;
        }
    };
    let Some(fd) = place(nam, stream.into_raw_fd(), target) else {
        return 1;
    };
    setiparam("REPLY", i64::from(fd));
    if verbose {
        // As C prints the path: an abstract name, starting with a NUL,
        // shows as nothing.
        let shown: Vec<u8> = name.iter().copied().take_while(|&b| b != 0).collect();
        sys::out(&format!("{} is now on fd {}\n", bytes_to_zstr(&shown), fd));
    }
    0
}
