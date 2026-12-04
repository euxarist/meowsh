//! Terminal capabilities for the display code: zsh's tcstr/tclen table
//! (init.c's init_term) with tcout(), tcoutarg(), tcmultout() and
//! tsetcap(). meowsh has no curses, so the strings are fixed xterm and
//! vt100 descriptions, kept as terminfo has them (padding included, since
//! zsh compares their lengths when choosing motions). Only the colour
//! capabilities are read from the terminal's terminfo entry.

use super::write_bytes;
use crate::zle::termctl;
use crate::zle::terminfo::{Cap, Entry};
use std::cell::{Cell, RefCell};

pub(super) const TERM_BAD: u32 = 0x01;
pub(super) const TERM_UNKNOWN: u32 = 0x02;
pub(super) const TERM_NOUP: u32 = 0x04;
pub(super) const TERM_SHORT: u32 = 0x08;

pub(super) const TCCLEARSCREEN: usize = 0;
pub(super) const TCLEFT: usize = 1;
pub(super) const TCMULTLEFT: usize = 2;
pub(super) const TCRIGHT: usize = 3;
pub(super) const TCMULTRIGHT: usize = 4;
pub(super) const TCUP: usize = 5;
pub(super) const TCMULTUP: usize = 6;
pub(super) const TCDOWN: usize = 7;
pub(super) const TCMULTDOWN: usize = 8;
pub(super) const TCDEL: usize = 9;
pub(super) const TCMULTDEL: usize = 10;
pub(super) const TCINS: usize = 11;
pub(super) const TCMULTINS: usize = 12;
pub(super) const TCCLEAREOD: usize = 13;
pub(super) const TCCLEAREOL: usize = 14;
pub(super) const TCINSLINE: usize = 15;
pub(super) const TCDELLINE: usize = 16;
pub(super) const TCNEXTTAB: usize = 17;
pub(super) const TCBOLDFACEBEG: usize = 18;
pub(super) const TCFAINTBEG: usize = 19;
pub(super) const TCSTANDOUTBEG: usize = 20;
pub(super) const TCUNDERLINEBEG: usize = 21;
pub(super) const TCITALICSBEG: usize = 22;
pub(super) const TCALLATTRSOFF: usize = 23;
pub(super) const TCSTANDOUTEND: usize = 24;
pub(super) const TCUNDERLINEEND: usize = 25;
pub(super) const TCITALICSEND: usize = 26;
pub(super) const TCHORIZPOS: usize = 27;
const TCSAVECURSOR: usize = 32;
const TCRESTRCURSOR: usize = 33;
const TCBACKSPACE: usize = 34;
pub(super) const TCFGCOLOUR: usize = 35;
pub(super) const TCBGCOLOUR: usize = 36;
const TC_COUNT: usize = 39;

// zsh's tccapnams: what `zle -T tc` functions are passed.
const NAMES: [&str; TC_COUNT] = [
    "cl", "le", "LE", "nd", "RI", "up", "UP", "do", "DO", "dc", "DC", "ic", "IC", "cd", "ce", "al",
    "dl", "ta", "md", "mh", "so", "us", "ZH", "me", "se", "ue", "ZR", "ch", "ku", "kd", "kl", "kr",
    "sc", "rc", "bc", "AF", "AB", "vi", "ve",
];

// ncurses' xterm (xterm-new) entry.
const XTERM: &[(&str, &str)] = &[
    ("cl", "\x1b[H\x1b[2J"),
    ("le", "\x08"),
    ("LE", "\x1b[%p1%dD"),
    ("nd", "\x1b[C"),
    ("RI", "\x1b[%p1%dC"),
    ("up", "\x1b[A"),
    ("UP", "\x1b[%p1%dA"),
    ("do", "\n"),
    ("DO", "\x1b[%p1%dB"),
    ("dc", "\x1b[P"),
    ("DC", "\x1b[%p1%dP"),
    ("IC", "\x1b[%p1%d@"),
    ("cd", "\x1b[J"),
    ("ce", "\x1b[K"),
    ("al", "\x1b[L"),
    ("dl", "\x1b[M"),
    ("ta", "\t"),
    ("md", "\x1b[1m"),
    ("mh", "\x1b[2m"),
    ("so", "\x1b[7m"),
    ("us", "\x1b[4m"),
    ("ZH", "\x1b[3m"),
    ("me", "\x1b(B\x1b[m"),
    ("se", "\x1b[27m"),
    ("ue", "\x1b[24m"),
    ("ZR", "\x1b[23m"),
    ("ch", "\x1b[%i%p1%dG"),
    ("ku", "\x1bOA"),
    ("kd", "\x1bOB"),
    ("kl", "\x1bOD"),
    ("kr", "\x1bOC"),
    ("sc", "\x1b7"),
    ("rc", "\x1b8"),
    ("AF", "\x1b[3%p1%dm"),
    ("AB", "\x1b[4%p1%dm"),
    ("vi", "\x1b[?25l"),
    ("ve", "\x1b[?12l\x1b[?25h"),
];

// xterm-256color differs from xterm in its colours.
const XTERM_256: &[(&str, &str)] = &[
    (
        "AF",
        "\x1b[%?%p1%{8}%<%t3%p1%d%e%p1%{16}%<%t9%p1%{8}%-%d%e38;5;%p1%d%;m",
    ),
    (
        "AB",
        "\x1b[%?%p1%{8}%<%t4%p1%d%e%p1%{16}%<%t10%p1%{8}%-%d%e48;5;%p1%d%;m",
    ),
];

// ncurses' vt100 entry.
const VT100: &[(&str, &str)] = &[
    ("cl", "\x1b[H\x1b[J$<50>"),
    ("le", "\x08"),
    ("LE", "\x1b[%p1%dD"),
    ("nd", "\x1b[C$<2>"),
    ("RI", "\x1b[%p1%dC"),
    ("up", "\x1b[A$<2>"),
    ("UP", "\x1b[%p1%dA"),
    ("do", "\n"),
    ("DO", "\x1b[%p1%dB"),
    ("cd", "\x1b[J$<50>"),
    ("ce", "\x1b[K$<3>"),
    ("ta", "\t"),
    ("md", "\x1b[1m$<2>"),
    ("so", "\x1b[7m$<2>"),
    ("us", "\x1b[4m$<2>"),
    ("me", "\x1b[m\x0f$<2>"),
    ("se", "\x1b[m$<2>"),
    ("ue", "\x1b[m$<2>"),
    ("ku", "\x1bOA"),
    ("kd", "\x1bOB"),
    ("kl", "\x1bOD"),
    ("kr", "\x1bOC"),
    ("sc", "\x1b7"),
    ("rc", "\x1b8"),
];

// ncurses' dumb entry has no motions at all.
const DUMB: &[(&str, &str)] = &[("do", "\n")];

struct Term {
    name: String,
    flags: u32,
    caps: Vec<Option<String>>,
    am: bool,
    colours: i32,
    // Whether the terminfo database has the type (zsh's tgetent found
    // it), or there is no database to say.
    known: bool,
    // The terminal's own terminfo entry, for $terminfo and $termcap.
    info: Option<Entry>,
}

thread_local! {
    static TERM: RefCell<Option<Term>> = const { RefCell::new(None) };
    static SHORT: Cell<bool> = const { Cell::new(false) };
}

fn build(name: &str) -> Term {
    let mut t = Term {
        name: name.to_string(),
        flags: 0,
        caps: vec![None; TC_COUNT],
        am: false,
        colours: 0,
        known: false,
        info: None,
    };
    if name.is_empty() {
        t.flags = TERM_UNKNOWN;
        return t;
    }
    let (tables, am, colours): (Vec<&[(&str, &str)]>, bool, i32) = if name == "dumb" {
        (vec![DUMB], true, -1)
    } else if name.starts_with("vt1") {
        (vec![VT100], true, -1)
    } else if name.contains("256color") {
        (vec![XTERM_256, XTERM], true, 256)
    } else if name.contains("88color") || name == "rxvt-unicode" {
        (vec![XTERM_256, XTERM], true, 88)
    } else {
        (vec![XTERM], true, 8)
    };
    t.am = am;
    t.colours = colours;
    for (i, cap) in NAMES.iter().enumerate() {
        t.caps[i] = tables
            .iter()
            .find_map(|tb| tb.iter().find(|(n, _)| n == cap))
            .map(|(_, v)| v.to_string());
    }
    t.known = terminfo_path(name).is_some()
        || ![
            "/etc/terminfo",
            "/lib/terminfo",
            "/usr/share/terminfo",
            "/usr/lib/terminfo",
        ]
        .iter()
        .any(|d| std::path::Path::new(d).is_dir());
    // zsh takes colours from terminfo; the tables only guess them from
    // the name, which leaves terminals like foot at 8 colours.
    if let Some(ti) = terminfo_path(name).and_then(|p| Entry::read(&p)) {
        const COLORS: usize = 13;
        const SETAF: usize = 359;
        const SETAB: usize = 360;
        t.colours = ti.num(COLORS);
        t.caps[TCFGCOLOUR] = ti.string(SETAF);
        t.caps[TCBGCOLOUR] = ti.string(SETAB);
        t.info = Some(ti);
    }
    // init_term's fixups.
    if t.caps[TCUP].is_none() {
        t.flags |= TERM_NOUP;
    }
    if t.caps[TCBACKSPACE].is_none() {
        t.caps[TCBACKSPACE] = Some("\x08".into());
    }
    if t.caps[TCLEFT].is_none() {
        t.caps[TCLEFT] = t.caps[TCBACKSPACE].clone();
    }
    if t.caps[TCSAVECURSOR].is_some() && t.caps[TCRESTRCURSOR].is_none() {
        t.caps[TCSAVECURSOR] = None;
    }
    if t.caps[TCDOWN]
        .as_deref()
        .is_some_and(|s| s.starts_with('\n'))
    {
        t.caps[TCDOWN] = None;
    }
    if t.caps[TCCLEARSCREEN].is_none() {
        t.caps[TCCLEARSCREEN] = Some("\x0c".into());
    }
    for (cap, def) in [
        (TCITALICSBEG, "\x1b[3m"),
        (TCITALICSEND, "\x1b[23m"),
        (TCFAINTBEG, "\x1b[2m"),
    ] {
        if t.caps[cap].is_none() {
            t.caps[cap] = Some(def.into());
        }
    }
    t
}

/// Finds `name` in the terminfo database as ncurses searches it.
fn terminfo_path(name: &str) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let first = name.chars().next()?;
    if name.contains('/') {
        return None;
    }
    // The shell's parameters are its environment: a TERMINFO set before
    // TERM is assigned applies, as it does for ncurses under zsh.
    let var = |name: &str| crate::shell::var_get_opt(name).filter(|v| !v.is_empty());
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = var("TERMINFO") {
        dirs.push(d.into());
    }
    if let Some(h) = var("HOME") {
        dirs.push(PathBuf::from(h).join(".terminfo"));
    }
    let system = ["/etc/terminfo", "/lib/terminfo", "/usr/share/terminfo"];
    match var("TERMINFO_DIRS") {
        Some(list) => {
            for d in list.split(':') {
                if d.is_empty() {
                    dirs.extend(system.iter().map(PathBuf::from));
                } else {
                    dirs.push(d.into());
                }
            }
        }
        None => dirs.extend(system.iter().map(PathBuf::from)),
    }
    dirs.push("/usr/lib/terminfo".into());
    dirs.into_iter().find_map(|d| {
        [first.to_string(), format!("{:02x}", first as u32)]
            .into_iter()
            .map(|sub| d.join(sub).join(name))
            .find(|p| p.is_file())
    })
}

/// Rereads the description when $TERM has changed (zsh reinitialises
/// the terminal when TERM is assigned).
pub(super) fn reload() {
    let name = crate::shell::var_get_opt("TERM").unwrap_or_default();
    TERM.with(|t| {
        let mut t = t.borrow_mut();
        if t.as_ref().is_none_or(|t| t.name != name) {
            *t = Some(build(&name));
        }
    });
}

// The description as last loaded. Drawing asks thousands of times per
// refresh, so $TERM is looked at again only by reload(), which each
// refresh and each parameter lookup starts with.
fn with<R>(f: impl FnOnce(&Term) -> R) -> R {
    if TERM.with(|t| t.borrow().is_none()) {
        reload();
    }
    TERM.with(|t| f(t.borrow().as_ref().expect("terminal description")))
}

fn raw(cap: usize) -> Option<String> {
    with(|t| t.caps[cap].clone())
}

pub(super) fn tclen(cap: usize) -> i32 {
    with(|t| t.caps[cap].as_ref().map_or(0, |s| s.len() as i32))
}

pub(super) fn tccan(cap: usize) -> bool {
    tclen(cap) != 0
}

pub(super) fn hasam() -> bool {
    with(|t| t.am)
}

/// The text styles a prompt may use: bold, underline, standout, colour.
/// As in zsh, none on a terminal type that is not known, and each only
/// where the terminal has it (`TERM=dumb` has none).
pub fn prompt_styles() -> [bool; 4] {
    // A prompt can be expanded with no refresh before it.
    reload();
    with(|t| {
        let can = |cap: usize| t.known && t.caps[cap].is_some();
        [
            can(TCBOLDFACEBEG),
            can(TCUNDERLINEBEG),
            can(TCSTANDOUTBEG),
            t.known && t.colours > 0,
        ]
    })
}

pub(super) fn tccolours() -> i32 {
    with(|t| t.colours)
}

pub(super) fn termflags() -> u32 {
    with(|t| t.flags)
        | (if SHORT.with(|s| s.get()) {
            TERM_SHORT
        } else {
            0
        })
}

pub(super) fn set_short(on: bool) {
    SHORT.with(|s| s.set(on));
}

/// What tputs sends for `s`: padding is dropped, as for a terminal with
/// xon/xoff flow control.
fn tputs(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("$<") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find('>') {
            Some(e)
                if after[..e]
                    .chars()
                    .all(|c| c.is_ascii_digit() || matches!(c, '.' | '*' | '/')) =>
            {
                rest = &after[e + 1..];
            }
            _ => {
                out.push_str("$<");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// tgoto(cap, arg, arg) for terminfo strings: a small tparm.
fn tparm(fmt: &str, arg: i32) -> String {
    tparm_n(fmt, &[arg, arg])
}

/// tparm() with up to nine parameters.
fn tparm_n(fmt: &str, args: &[i32]) -> String {
    let b = fmt.as_bytes();
    let mut out: Vec<u8> = Vec::new();
    let mut stack: Vec<i32> = Vec::new();
    let mut params = [0i32; 9];
    for (p, a) in params.iter_mut().zip(args) {
        *p = *a;
    }
    // %P and %g: the dynamic (a-z) and static (A-Z) variables.
    let mut vars = [0i32; 52];
    let var = |c: u8| match c {
        b'a'..=b'z' => Some((c - b'a') as usize),
        b'A'..=b'Z' => Some((c - b'A') as usize + 26),
        _ => None,
    };
    let mut i = 0;
    // Skips a conditional branch: to the matching %e (when `to_else`) or %;.
    let skip = |i: &mut usize, to_else: bool| {
        let mut level = 0;
        while *i + 1 < b.len() {
            if b[*i] != b'%' {
                *i += 1;
                continue;
            }
            let c = b[*i + 1];
            *i += 2;
            match c {
                b'?' => level += 1,
                b';' if level == 0 => return,
                b';' => level -= 1,
                b'e' if level == 0 && to_else => return,
                _ => {}
            }
        }
        *i = b.len();
    };
    while i < b.len() {
        if b[i] != b'%' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let Some(&c) = b.get(i + 1) else {
            break;
        };
        i += 2;
        match c {
            b'%' => out.push(b'%'),
            b'p' => {
                let n = b.get(i).map_or(0, |d| d.wrapping_sub(b'1') as usize);
                i += 1;
                stack.push(params.get(n).copied().unwrap_or(0));
            }
            b'd' => out.extend(stack.pop().unwrap_or(0).to_string().bytes()),
            // printf-style output: %2d, %03d, %x, ...
            b':' | b'#' | b' ' | b'.' | b'0'..=b'9' | b'o' | b'x' | b'X' | b's' => {
                let start = i - 1;
                while i <= b.len() && !matches!(b[i - 1], b'd' | b'o' | b'x' | b'X' | b's') {
                    i += 1;
                }
                let spec = &fmt[start..(i - 1).min(b.len())];
                let conv = b.get(i - 1).copied().unwrap_or(b'd');
                let spec = spec.trim_start_matches(':');
                let (flags, rest) =
                    spec.split_at(spec.len() - spec.trim_start_matches(['-', '+', '#', ' ']).len());
                let zero = rest.starts_with('0');
                let width = rest
                    .split('.')
                    .next()
                    .and_then(|w| w.parse::<usize>().ok())
                    .unwrap_or(0);
                let v = stack.pop().unwrap_or(0);
                let text = match conv {
                    b'o' => format!("{:o}", v),
                    b'x' => format!("{:x}", v),
                    b'X' => format!("{:X}", v),
                    _ => v.to_string(),
                };
                let pad = width.saturating_sub(text.len());
                if flags.contains('-') {
                    out.extend(text.bytes());
                    out.extend(std::iter::repeat_n(b' ', pad));
                } else {
                    out.extend(std::iter::repeat_n(if zero { b'0' } else { b' ' }, pad));
                    out.extend(text.bytes());
                }
            }
            b'P' => {
                let v = stack.pop().unwrap_or(0);
                if let Some(k) = b.get(i).copied().and_then(var) {
                    vars[k] = v;
                }
                i += 1;
            }
            b'g' => {
                stack.push(b.get(i).copied().and_then(var).map_or(0, |k| vars[k]));
                i += 1;
            }
            b'l' => {
                let v = stack.pop().unwrap_or(0);
                stack.push(v.to_string().len() as i32);
            }
            b'c' => out.push(stack.pop().unwrap_or(0) as u8),
            b'i' => {
                params[0] += 1;
                params[1] += 1;
            }
            b'\'' => {
                stack.push(b.get(i).copied().unwrap_or(0) as i32);
                i += 2;
            }
            b'{' => {
                let mut n = 0i32;
                while i < b.len() && b[i].is_ascii_digit() {
                    n = n * 10 + (b[i] - b'0') as i32;
                    i += 1;
                }
                i += 1;
                stack.push(n);
            }
            b'<' | b'>' | b'=' | b'+' | b'-' | b'*' | b'/' | b'm' | b'&' | b'|' | b'^' | b'A'
            | b'O' => {
                let y = stack.pop().unwrap_or(0);
                let x = stack.pop().unwrap_or(0);
                stack.push(match c {
                    b'<' => (x < y) as i32,
                    b'>' => (x > y) as i32,
                    b'=' => (x == y) as i32,
                    b'+' => x.wrapping_add(y),
                    b'-' => x.wrapping_sub(y),
                    b'*' => x.wrapping_mul(y),
                    b'/' => x.checked_div(y).unwrap_or(0),
                    b'm' => x.checked_rem(y).unwrap_or(0),
                    b'&' => x & y,
                    b'|' => x | y,
                    b'^' => x ^ y,
                    b'A' => (x != 0 && y != 0) as i32,
                    _ => (x != 0 || y != 0) as i32,
                });
            }
            b'!' => {
                let x = stack.pop().unwrap_or(0);
                stack.push((x == 0) as i32);
            }
            b'~' => {
                let x = stack.pop().unwrap_or(0);
                stack.push(!x);
            }
            b't' => {
                if stack.pop().unwrap_or(0) == 0 {
                    skip(&mut i, true);
                }
            }
            b'e' => skip(&mut i, false),
            _ => {}
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// tputs(tgoto(tcstr[cap], arg, arg)): the sequence for a capability
/// with a parameter, bypassing `zle -T tc` (as zsh's colour code does).
pub(super) fn tgoto_str(cap: usize, arg: i32) -> String {
    raw(cap).map(|s| tputs(&tparm(&s, arg))).unwrap_or_default()
}

/// zsh's tcout(): through the `zle -T tc` function when there is one.
pub(super) fn tcout(cap: usize) {
    let out = match termctl::tcout(NAMES[cap], None) {
        Some(s) => s,
        None => raw(cap).map(|s| tputs(&s)).unwrap_or_default(),
    };
    write_bytes(out.as_bytes());
}

/// zsh's tcoutarg().
pub(super) fn tcoutarg(cap: usize, arg: i32) {
    let out = match termctl::tcout(NAMES[cap], Some(arg)) {
        Some(s) => s,
        None => tgoto_str(cap, arg),
    };
    write_bytes(out.as_bytes());
}

/// zsh's tcmultout(): `ct` repeats of `cap`, or `multcap` once when that
/// is no longer.
pub(super) fn tcmultout(cap: usize, multcap: usize, ct: i32) -> bool {
    if tccan(multcap) && (!tccan(cap) || tclen(multcap) <= tclen(cap) * ct) {
        tcoutarg(multcap, ct);
        true
    } else if tccan(cap) {
        for _ in 0..ct {
            tcout(cap);
        }
        true
    } else {
        false
    }
}

/// zsh's tsetcap(cap, 0): straight to the terminal, never through
/// `zle -T tc`.
pub(super) fn tsetcap(cap: usize) {
    if tccan(cap) && termflags() & (TERM_NOUP | TERM_BAD | TERM_UNKNOWN) == 0 {
        if let Some(s) = raw(cap) {
            write_bytes(tputs(&s).as_bytes());
        }
    }
}

const TERMINFO_MAP: &[(&str, &str)] = &[
    ("clear", "cl"),
    ("cub1", "le"),
    ("cub", "LE"),
    ("cuf1", "nd"),
    ("cuf", "RI"),
    ("cuu1", "up"),
    ("cuu", "UP"),
    ("cud1", "do"),
    ("cud", "DO"),
    ("dch1", "dc"),
    ("dch", "DC"),
    ("ich1", "ic"),
    ("ich", "IC"),
    ("ed", "cd"),
    ("el", "ce"),
    ("il1", "al"),
    ("dl1", "dl"),
    ("ht", "ta"),
    ("bold", "md"),
    ("dim", "mh"),
    ("smso", "so"),
    ("smul", "us"),
    ("sitm", "ZH"),
    ("sgr0", "me"),
    ("rmso", "se"),
    ("rmul", "ue"),
    ("ritm", "ZR"),
    ("hpa", "ch"),
    ("kcuu1", "ku"),
    ("kcud1", "kd"),
    ("kcub1", "kl"),
    ("kcuf1", "kr"),
    ("sc", "sc"),
    ("rc", "rc"),
    ("setaf", "AF"),
    ("setab", "AB"),
    ("civis", "vi"),
    ("cnorm", "ve"),
];

// A capability by terminfo name or termcap code. The size of the screen
// is the shell's, as curses reports the window's and not the entry's.
fn lookup_cap(key: &str, termcap: bool) -> Option<Cap> {
    let size = |var: &str, def: i32| {
        crate::shell::var_get_opt(var)
            .and_then(|s| s.parse().ok())
            .unwrap_or(def)
    };
    let [lines, cols, colours] = if termcap {
        ["li", "co", "Co"]
    } else {
        ["lines", "cols", "colors"]
    };
    if key == lines {
        return Some(Cap::Num(size("LINES", 24)));
    }
    if key == cols {
        return Some(Cap::Num(size("COLUMNS", 80)));
    }
    reload();
    with(|t| match &t.info {
        Some(info) => info.cap(key, termcap),
        // No entry for this terminal: what the built-in description has.
        None if key == colours => (t.colours >= 0).then_some(Cap::Num(t.colours)),
        None if key == "am" => Some(Cap::Flag(t.am)),
        None => {
            let code = if termcap {
                key
            } else {
                TERMINFO_MAP.iter().find(|(ti, _)| *ti == key)?.1
            };
            let i = NAMES.iter().position(|&n| n == code)?;
            t.caps[i].clone().map(Cap::Str)
        }
    })
}

pub fn termcap_lookup(key: &str) -> Option<String> {
    lookup_cap(key, true).map(Cap::text)
}

pub fn terminfo_lookup(key: &str) -> Option<String> {
    lookup_cap(key, false).map(Cap::text)
}

fn entries(termcap: bool) -> Vec<(String, String)> {
    reload();
    let listed = with(|t| t.info.as_ref().map(|info| info.entries(termcap)));
    let mut out = listed.unwrap_or_else(|| {
        let names: Vec<&str> = if termcap {
            ["Co", "am"].into_iter().chain(NAMES).collect()
        } else {
            ["colors", "am"]
                .into_iter()
                .chain(TERMINFO_MAP.iter().map(|(ti, _)| *ti))
                .collect()
        };
        names
            .into_iter()
            .filter_map(|n| Some((n.to_string(), lookup_cap(n, termcap)?.text())))
            .collect()
    });
    // The screen's size is always there, whatever the entry says.
    for name in if termcap {
        ["co", "li"]
    } else {
        ["cols", "lines"]
    } {
        let Some(v) = lookup_cap(name, termcap).map(Cap::text) else {
            continue;
        };
        match out.iter_mut().find(|(k, _)| k == name) {
            Some(e) => e.1 = v,
            None => out.push((name.to_string(), v)),
        }
    }
    out
}

pub fn termcap_entries() -> Vec<(String, String)> {
    entries(true)
}

pub fn terminfo_entries() -> Vec<(String, String)> {
    entries(false)
}

// C's atoi(): the leading number, or 0.
fn atoi(s: &str) -> i32 {
    let s = s.trim_start();
    let end = s
        .char_indices()
        .find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && matches!(c, '-' | '+'))))
        .map_or(s.len(), |(i, _)| i);
    s[..end].parse().unwrap_or(0)
}

pub fn builtin_echoti(words: &[String]) -> i32 {
    let Some(cap) = words.get(1) else {
        crate::shell::builtin_err("echoti", "not enough arguments");
        return 1;
    };
    let val = match lookup_cap(cap, false) {
        Some(Cap::Str(s)) if !s.is_empty() => s,
        Some(Cap::Str(_)) | None => {
            crate::shell::builtin_err("echoti", &format!("no such terminfo capability: {}", cap));
            return 1;
        }
        Some(other) => {
            crate::sys::out(&format!("{}\n", other.text()));
            return 0;
        }
    };
    let args: Vec<i32> = words[2..].iter().map(|s| atoi(s)).collect();
    if args.len() > 9 {
        crate::shell::builtin_err("echoti", "too many arguments");
        return 1;
    }
    crate::sys::out(&if args.is_empty() {
        tputs(&val)
    } else {
        tputs(&tparm_n(&val, &args))
    });
    0
}

pub fn builtin_echotc(words: &[String]) -> i32 {
    let Some(cap) = words.get(1) else {
        crate::shell::builtin_err("echotc", "not enough arguments");
        return 1;
    };
    let val = match lookup_cap(cap, true) {
        Some(Cap::Str(s)) if !s.is_empty() => s,
        Some(Cap::Str(_)) | None => {
            crate::shell::builtin_err("echotc", &format!("no such capability: {}", cap));
            return 1;
        }
        Some(other) => {
            crate::sys::out(&format!("{}\n", other.text()));
            return 0;
        }
    };
    // zsh counts the arguments the string takes by its conversions.
    let b = val.as_bytes();
    let argct = (0..b.len().saturating_sub(1))
        .filter(|&i| b[i] == b'%' && matches!(b[i + 1], b'd' | b'2' | b'3' | b'.' | b'+'))
        .count();
    let args = &words[2..];
    if args.len() != argct {
        crate::shell::builtin_err(
            "echotc",
            if args.len() < argct {
                "not enough arguments"
            } else {
                "too many arguments"
            },
        );
        return 1;
    }
    crate::sys::out(&if argct == 0 {
        tputs(&val)
    } else {
        // As zsh's tgoto(): <lines> <columns> for `cm`.
        let first = atoi(&args[0]);
        tputs(&tparm_n(
            &val,
            &[first, args.get(1).map_or(first, |s| atoi(s))],
        ))
    });
    0
}
