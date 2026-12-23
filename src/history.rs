//! zsh-style history expansion (BANG_HIST): `!!`, `!n`, `!-n`, `!str`,
//! `!?str?`, word designators (`:0`, `:$`, `:2-4`, `!$`, `!*`, ...) and
//! modifiers (`:h`, `:s/a/b/`, ...), plus `^old^new` at the start.

/// Expands history references in an input line. `history` holds the
/// earlier lines, oldest first; event numbers count from 1. Returns the
/// new line, or an error message.
pub fn expand(line: &str, history: &[String]) -> Result<String, String> {
    let c: Vec<char> = line.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    // `^old^new^` is `!!:s/old/new/`.
    if c.first() == Some(&'^') {
        let rest: String = c[1..].iter().collect();
        let mut parts = rest.splitn(3, '^');
        let old = parts.next().unwrap_or("").to_string();
        let new = parts
            .next()
            .unwrap_or("")
            .trim_end_matches('\n')
            .to_string();
        let tail = parts.next().unwrap_or("").to_string();
        let last = history.last().ok_or("no previous command")?;
        let replaced = last.replacen(&old, &new, 1);
        return Ok(format!(
            "{}{}",
            replaced.trim_end_matches('\n'),
            if tail.is_empty() {
                "\n".to_string()
            } else {
                tail
            }
        ));
    }
    let mut in_squote = false;
    while i < c.len() {
        let ch = c[i];
        if ch == '\\' && c.get(i + 1) == Some(&'!') {
            out.push('!');
            i += 2;
            continue;
        }
        if ch == '\'' {
            in_squote = !in_squote;
        }
        if ch != '!' || in_squote {
            out.push(ch);
            i += 1;
            continue;
        }
        // `!` before a blank, `=` or `(` is literal, and so is one with
        // neither event nor word designator (`&!;`, `!}`, `!'`).
        let Some(&n) = c.get(i + 1) else {
            out.push('!');
            i += 1;
            continue;
        };
        if matches!(
            n,
            ' ' | '\t' | '\n' | '=' | '(' | ';' | '}' | '\'' | '"' | '`'
        ) {
            out.push('!');
            i += 1;
            continue;
        }
        i += 1;
        // The event.
        let braced = c.get(i) == Some(&'{');
        if braced {
            i += 1;
        }
        let Some(&first) = c.get(i).filter(|&&ch| ch != '\n') else {
            return Err("'}' expected".to_string());
        };
        let event: String = match first {
            '!' => {
                i += 1;
                last(history)?
            }
            '#' => {
                i += 1;
                out.clone()
            }
            '-' | '0'..='9' => {
                let start = i;
                i += 1;
                while c.get(i).is_some_and(char::is_ascii_digit) {
                    i += 1;
                }
                let n: i64 = c[start..i]
                    .iter()
                    .collect::<String>()
                    .parse()
                    .map_err(|_| "bad history event".to_string())?;
                let idx = if n < 0 {
                    history.len() as i64 + n
                } else {
                    n - 1
                };
                history
                    .get(usize::try_from(idx).map_err(|_| no_event(n))?)
                    .cloned()
                    .ok_or_else(|| no_event(n))?
            }
            '?' => {
                i += 1;
                let start = i;
                while i < c.len() && c[i] != '?' && c[i] != '\n' {
                    i += 1;
                }
                let pat: String = c[start..i].iter().collect();
                if c.get(i) == Some(&'?') {
                    i += 1;
                }
                history
                    .iter()
                    .rev()
                    .find(|h| h.contains(&pat))
                    .cloned()
                    .ok_or_else(|| format!("no such event: {}", pat))?
            }
            // `!$`, `!^`, `!*`, `!:...`: words of the last command.
            '$' | '^' | '*' | ':' | '%' => last(history)?,
            _ => {
                let start = i;
                while i < c.len()
                    && !matches!(
                        c[i],
                        ' ' | '\t'
                            | '\n'
                            | ':'
                            | '^'
                            | '$'
                            | '*'
                            | '%'
                            | '}'
                            | ';'
                            | '&'
                            | '|'
                            | '"'
                            | '\''
                    )
                {
                    i += 1;
                }
                let pfx: String = c[start..i].iter().collect();
                history
                    .iter()
                    .rev()
                    .find(|h| h.starts_with(&pfx))
                    .cloned()
                    .ok_or_else(|| format!("event not found: {}", pfx))?
            }
        };
        let event = event.trim_end_matches('\n').to_string();
        // Word designators.
        let words = crate::expand::split_shell_words(&event);
        let mut text = event.clone();
        let designator = match c.get(i) {
            Some(':')
                if c.get(i + 1)
                    .is_some_and(|d| d.is_ascii_digit() || matches!(d, '$' | '^' | '*' | '-')) =>
            {
                i += 1;
                true
            }
            // hist.c reads a word designator right after any event, so
            // `!!2`, `!#1`, `!?str?3` and `!!-2` need no colon (a number
            // after `!` or `!-` is already part of the event).
            Some('$' | '^' | '*' | '-' | '0'..='9') => true,
            _ => false,
        };
        if designator {
            let pick = |k: &str, i: &mut usize| -> Option<usize> {
                let _ = k;
                match c.get(*i) {
                    Some('$') => {
                        *i += 1;
                        Some(words.len().saturating_sub(1))
                    }
                    Some('^') => {
                        *i += 1;
                        Some(1)
                    }
                    Some(d) if d.is_ascii_digit() => {
                        let start = *i;
                        while c.get(*i).is_some_and(char::is_ascii_digit) {
                            *i += 1;
                        }
                        c[start..*i].iter().collect::<String>().parse().ok()
                    }
                    _ => None,
                }
            };
            let (from, to);
            if c.get(i) == Some(&'*') {
                i += 1;
                from = 1;
                to = words.len().saturating_sub(1);
            } else {
                from = if c.get(i) == Some(&'-') {
                    0
                } else {
                    pick("from", &mut i).unwrap_or(0)
                };
                if c.get(i) == Some(&'-') {
                    i += 1;
                    to = match pick("to", &mut i) {
                        Some(t) => t,
                        None if c.get(i) == Some(&'*') || c.get(i) == Some(&'$') => {
                            i += 1;
                            words.len().saturating_sub(1)
                        }
                        // `x-`: up to but not including the last word.
                        None => words.len().saturating_sub(2),
                    };
                } else if c.get(i) == Some(&'*') {
                    i += 1;
                    to = words.len().saturating_sub(1);
                } else {
                    to = from;
                }
            }
            if from >= words.len() || to >= words.len() {
                return Err("no such word in event".to_string());
            }
            text = words[from..=to.max(from)].join(" ");
        }
        // Modifiers apply to each word chosen.
        if c.get(i) == Some(&':') {
            // As zsh reads history modifiers, `\\` is one backslash.
            let raw: String = c[i..].iter().collect();
            let mods: Vec<char> = raw.replace("\\\\", "\\").chars().collect();
            let (res, used_m) = crate::expand::history_modifiers(&text, &mods);
            // Map the length used back onto the original text.
            let consumed: String = mods[..used_m].iter().collect();
            let used = if used_m == 0 {
                0
            } else {
                let mut k = 0;
                let mut seen = String::new();
                while k < c.len() - i && seen.replace("\\\\", "\\") != consumed {
                    seen.push(c[i + k]);
                    k += 1;
                }
                k
            };
            if used > 0 {
                text = res;
                i += used;
            }
        }
        if braced {
            // zsh wants the brace closed: `!{!` alone is an error.
            if c.get(i) != Some(&'}') {
                return Err("'}' expected".to_string());
            }
            i += 1;
        }
        out.push_str(&text);
    }
    Ok(out)
}

fn last(history: &[String]) -> Result<String, String> {
    history
        .last()
        .cloned()
        .ok_or_else(|| "no previous command".to_string())
}

fn no_event(n: i64) -> String {
    format!("no such event: {}", n)
}

/// A history entry with its start time: the command, and the epoch
/// second it started at, where that is known.
pub type TimedEntry = (Option<u64>, String);

/// Seconds since the epoch, the form history start times are kept in.
pub fn epoch_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The timestamp a history listing shows for an entry: its start time
/// in local time, or an empty string when the time is not known (an
/// entry read from a history file that does not record times).
pub fn stamp_column(when: Option<u64>) -> String {
    when.and_then(|s| crate::zdatetime::format_epoch(s as i64))
        .unwrap_or_default()
}

/// Writes `entries` in zsh's history file format (savehistfile): a
/// newline inside an entry is backslash-newline, an entry ending in a
/// backslash gets a space so it does not continue, and a leading `:` is
/// escaped.
pub fn write_zsh_file(path: &str, entries: &[String], append: bool) -> std::io::Result<()> {
    let timed: Vec<TimedEntry> = entries.iter().map(|e| (None, e.clone())).collect();
    write_zsh_file_timed(path, &timed, append)
}

// The on-disk text for `entries`, in zsh's history format.
fn zsh_file_text(entries: &[TimedEntry]) -> String {
    let mut text = String::new();
    for (when, e) in entries {
        match when {
            Some(start) => text.push_str(&extended_line(*start, 0, e)),
            None => {
                if e.starts_with(':') {
                    text.push('\\');
                }
                push_entry(&mut text, e);
            }
        }
    }
    text
}

/// Like `write_zsh_file`, but an entry with a known start time is
/// written in zsh's extended format (`: start:0;command`), so the time
/// survives the round trip. The elapsed time is not kept in memory, so
/// it is written as 0; the live history file's own lines, appended as
/// commands run, carry the real one.
pub fn write_zsh_file_timed(
    path: &str,
    entries: &[TimedEntry],
    append: bool,
) -> std::io::Result<()> {
    use std::io::Write;
    let text = zsh_file_text(entries);
    // A history file holds everything the user typed, including secrets
    // pasted at a prompt: create it owner-only, like open_locked does,
    // instead of leaving its permissions to the umask.
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .append(append)
            .truncate(!append)
            .mode(0o600)
            .open(crate::shell::os_path(path))?
    };
    #[cfg(not(unix))]
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .append(append)
        .truncate(!append)
        .open(crate::shell::os_path(path))?;
    f.write_all(text.as_bytes())
}

// One entry and its newline, escaped as savehistfile does.
fn push_entry(text: &mut String, e: &str) {
    let mut end_backslashes = false;
    for c in e.chars() {
        if c == '\n' {
            text.push('\\');
        }
        end_backslashes = c == '\\' || (end_backslashes && c == ' ');
        text.push(c);
    }
    if end_backslashes {
        text.push(' ');
    }
    text.push('\n');
}

/// A line of zsh's EXTENDED_HISTORY format: `: start:elapsed;command`,
/// both times in seconds.
pub fn extended_line(start: u64, elapsed: u64, entry: &str) -> String {
    let mut text = format!(": {}:{};", start, elapsed);
    push_entry(&mut text, entry);
    text
}

/// An entry appended to meowsh's history file whose command is still
/// running: where its line is, so the elapsed time can be filled in.
pub struct Appended {
    path: String,
    offset: u64,
    len: u64,
    start: u64,
    entry: String,
}

// The history file, locked against other shells until it is dropped.
// The file holds everything the user typed, including secrets pasted
// at a prompt, so the open is fd-checked: zsh follows a symlinked
// HISTFILE (a common dotfiles setup), but the opened file must be a
// regular file owned by the user, and a pre-existing file with loose
// permissions is tightened to 0600 on the fd (`.mode()` alone only
// applies at creation).
fn open_locked(path: &str) -> std::io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(crate::shell::os_path(path))?;
    let md = f.metadata()?;
    if !md.is_file() || md.uid() != unsafe { libc::geteuid() } {
        return Err(std::io::Error::from_raw_os_error(libc::EPERM));
    }
    if md.permissions().mode() & 0o077 != 0 {
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    if crate::sys::flock(f.as_raw_fd(), libc::LOCK_EX) != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

/// Why a history file could not be locked, with the system's error.
pub enum LockError {
    /// Another shell holds the lock.
    Held(i32),
    /// The lock can't be made at all.
    Failed(i32),
}

impl LockError {
    pub fn errno(&self) -> i32 {
        match *self {
            LockError::Held(e) | LockError::Failed(e) => e,
        }
    }
}

/// zsh's lock on a history file, `<file>.LOCK`, removed when dropped.
pub struct FileLock(std::path::PathBuf);

impl Drop for FileLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

// How old a lock must be before its shell is taken to have died.
const STALE_LOCK_SECS: i64 = 10;

/// Locks history file `path` the way zsh does, so the two can share one.
/// Waits for another shell to finish, and removes a lock left behind.
/// None under HIST_FCNTL_LOCK, which asks for no lock file.
pub fn lock_file(path: &str) -> Result<Option<FileLock>, LockError> {
    use std::os::unix::fs::MetadataExt;
    if crate::options::is_set("histfcntllock") {
        return Ok(None);
    }
    let name = format!("{}.LOCK", path);
    let lock = crate::shell::os_path(&name).into_owned();
    let owner = format!(
        "/pid-{}/host-{}",
        std::process::id(),
        crate::shell::var_get("HOST")
    );
    let failed = |e: std::io::Error| LockError::Failed(e.raw_os_error().unwrap_or(0));
    let mut longest_ms = 64;
    loop {
        match std::os::unix::fs::symlink(crate::shell::os_path(&owner), &lock) {
            Ok(()) => return Ok(Some(FileLock(lock))),
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {}
            Err(e) => return Err(failed(e)),
        }
        let made = match std::fs::symlink_metadata(&lock) {
            Ok(m) => m.mtime(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(failed(e)),
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let age = now - made;
        if age < -STALE_LOCK_SECS {
            return Err(LockError::Held(libc::EEXIST));
        }
        if age >= STALE_LOCK_SECS {
            match std::fs::remove_file(&lock) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(failed(e)),
                _ => continue,
            }
        }
        // A random wait, so that shells ending together don't collide.
        let ms = 1 + u64::from(crate::sys::random_u32()) % longest_ms;
        std::thread::sleep(std::time::Duration::from_millis(ms));
        longest_ms = (longest_ms * 2).min(1000);
    }
}

/// Appends `entry` to meowsh's history file with the time it started and
/// an elapsed time of 0, so the line is on disk before the command runs.
pub fn append_timed(path: &str, entry: &str, start: u64) -> std::io::Result<Appended> {
    use std::io::{Seek, SeekFrom, Write};
    let line = extended_line(start, 0, entry);
    let mut f = open_locked(path)?;
    let offset = f.seek(SeekFrom::End(0))?;
    f.write_all(line.as_bytes())?;
    Ok(Appended {
        path: path.to_string(),
        offset,
        len: line.len() as u64,
        start,
        entry: entry.to_string(),
    })
}

/// Fills in how long the command took. Only when its line is still the
/// last one: another shell may have appended since, and that is left
/// alone.
pub fn finish_timed(a: &Appended, elapsed: u64) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    if elapsed == 0 {
        return Ok(());
    }
    let mut f = open_locked(&a.path)?;
    if f.metadata()?.len() != a.offset + a.len {
        return Ok(());
    }
    f.set_len(a.offset)?;
    f.seek(SeekFrom::Start(a.offset))?;
    f.write_all(extended_line(a.start, elapsed, &a.entry).as_bytes())
}

// rustyline's history format, which meowsh used before: a "#V2" line, then
// one entry per line with backslashes and newlines escaped.
fn read_rustyline_text(text: &str) -> Vec<String> {
    text.lines()
        .filter(|l| *l != "#V2")
        .map(|l| {
            let mut out = String::new();
            let mut it = l.chars();
            while let Some(c) = it.next() {
                if c == '\\' {
                    match it.next() {
                        Some('n') => out.push('\n'),
                        Some(o) => out.push(o),
                        None => out.push('\\'),
                    }
                } else {
                    out.push(c);
                }
            }
            out
        })
        .collect()
}

/// Reads meowsh's history file. One still in the old rustyline format is
/// first rewritten in zsh's (its entries have no times), and the old file
/// kept beside it as `<path>.rustyline`.
pub fn read_own_file(path: &str) -> Vec<String> {
    read_own_file_timed(path)
        .into_iter()
        .map(|(_, e)| e)
        .collect()
}

/// Like `read_own_file`, but each entry keeps the start time its line
/// records, where it records one.
pub fn read_own_file_timed(path: &str) -> Vec<TimedEntry> {
    let old = std::fs::read(crate::shell::os_path(path))
        .ok()
        .filter(|d| d.starts_with(b"#V2\n"))
        .map(|d| read_rustyline_text(&String::from_utf8_lossy(&d)));
    if let Some(entries) = old {
        if convert_rustyline(path, &entries).is_err() {
            // Left as it was; nothing is appended in the other format.
            return entries.into_iter().map(|e| (None, e)).collect();
        }
    }
    read_zsh_file_timed(path).unwrap_or_default()
}

// Rewrites a rustyline-format history file in zsh's format, keeping
// the original beside it as `<path>.rustyline`. The converted file is
// written to a random sibling temp (mkstemp: O_EXCL, 0600 from
// creation) and renamed over the path: the old code wrote through the
// predictable name `{path}.new`, so a symlink planted there received
// the history contents and then a chmod to 0600.
fn convert_rustyline(path: &str, entries: &[String]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::fd::FromRawFd;
    let mut tmpl = format!("{}.newXXXXXX", path).into_bytes();
    tmpl.push(0);
    let fd = crate::sys::mkstemp(&mut tmpl);
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let tmp = String::from_utf8_lossy(&tmpl[..tmpl.len() - 1]).into_owned();
    let timed: Vec<TimedEntry> = entries.iter().map(|e| (None, e.clone())).collect();
    let written = {
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        f.write_all(zsh_file_text(&timed).as_bytes())
            .and_then(|_| f.sync_all())
    };
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let moved = std::fs::rename(path, format!("{}.rustyline", path))
        .and_then(|_| std::fs::rename(&tmp, path));
    if moved.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    moved
}

/// Reads a zsh history file (readhistline): backslash-newline continues
/// an entry, and the space after a final backslash goes.
pub fn read_zsh_file(path: &str) -> std::io::Result<Vec<String>> {
    Ok(read_zsh_file_timed(path)?
        .into_iter()
        .map(|(_, e)| e)
        .collect())
}

/// Like `read_zsh_file`, but an entry from an extended history line
/// (`: start:elapsed;command`) keeps its start time; any other entry
/// has none.
pub fn read_zsh_file_timed(path: &str) -> std::io::Result<Vec<TimedEntry>> {
    let data = std::fs::read(crate::shell::os_path(path))?;
    let text = String::from_utf8_lossy(&data);
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in text.split_inclusive('\n') {
        let line = line.strip_suffix('\n').unwrap_or(line);
        cur.push_str(line);
        if line.ends_with('\\') {
            cur.pop();
            cur.push('\n');
            continue;
        }
        let trimmed = cur.trim_end_matches(' ');
        if trimmed.len() != cur.len() && trimmed.ends_with('\\') {
            cur.pop();
        }
        // Extended history: `: start:elapsed;command`.
        let entry = match cur.strip_prefix(": ") {
            Some(rest) if rest.contains(';') => {
                let (meta, cmd) = rest.split_once(';').unwrap();
                let start = meta.split(':').next().and_then(|s| s.parse().ok());
                (start, cmd.to_string())
            }
            _ => (
                None,
                cur.strip_prefix('\\')
                    .filter(|r| r.starts_with(':'))
                    .unwrap_or(&cur)
                    .to_string(),
            ),
        };
        out.push(entry);
        cur.clear();
    }
    if !cur.is_empty() {
        out.push((None, cur));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_history_file_records_start_and_elapsed_times() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h").to_string_lossy().to_string();
        let a = append_timed(&path, "sleep 3", 100).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), ": 100:0;sleep 3\n");
        finish_timed(&a, 3).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), ": 100:3;sleep 3\n");
        // Another shell's line after it: the earlier one is left alone.
        let b = append_timed(&path, "print 'a\nb'", 104).unwrap();
        append_timed(&path, ": other; x\\", 105).unwrap();
        finish_timed(&b, 9).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            ": 100:3;sleep 3\n: 104:0;print 'a\\\nb'\n: 105:0;: other; x\\ \n"
        );
        assert_eq!(
            read_own_file(&path),
            ["sleep 3", "print 'a\nb'", ": other; x\\"]
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn locked_history_path_follows_a_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "original\n").unwrap();
        let link = dir.path().join("h");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let path = link.to_string_lossy().to_string();
        append_timed(&path, "secret command", 1).unwrap();
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "original\n: 1:0;secret command\n"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn locked_history_path_tightens_loose_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h");
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let p = path.to_string_lossy().to_string();
        append_timed(&p, "ls", 1).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn rustyline_conversion_ignores_a_planted_new_symlink() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h");
        std::fs::write(&path, "#V2\nls -l\n").unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "keep me\n").unwrap();
        std::os::unix::fs::symlink(&victim, dir.path().join("h.new")).unwrap();
        let p = path.to_string_lossy().to_string();
        assert_eq!(read_own_file(&p), ["ls -l"]);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep me\n");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "ls -l\n");
    }

    #[test]
    fn written_history_file_is_created_owner_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h").to_string_lossy().to_string();
        write_zsh_file(&path, &["ls -l".to_string()], false).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn old_rustyline_history_file_is_converted_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h").to_string_lossy().to_string();
        let old = "#V2\nls -l\nprint 'a\\nb' \\\\x\n: colon\n";
        std::fs::write(&path, old).unwrap();
        let want = ["ls -l", "print 'a\nb' \\x", ": colon"];
        assert_eq!(read_own_file(&path), want);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "ls -l\nprint 'a\\\nb' \\x\n\\: colon\n"
        );
        assert_eq!(
            std::fs::read_to_string(format!("{}.rustyline", path)).unwrap(),
            old
        );
        assert_eq!(read_own_file(&path), want);
    }

    #[test]
    fn timed_entries_keep_their_start_times() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h").to_string_lossy().to_string();
        let entries: Vec<TimedEntry> = vec![
            (Some(1_700_000_000), "echo one".to_string()),
            (None, "echo two".to_string()),
            (None, ": colon".to_string()),
            (Some(42), "print 'a\nb'".to_string()),
        ];
        write_zsh_file_timed(&path, &entries, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            ": 1700000000:0;echo one\necho two\n\\: colon\n: 42:0;print 'a\\\nb'\n"
        );
        assert_eq!(read_zsh_file_timed(&path).unwrap(), entries);
        assert_eq!(
            read_zsh_file(&path).unwrap(),
            ["echo one", "echo two", ": colon", "print 'a\nb'"]
        );
        assert_eq!(read_own_file_timed(&path), entries);
    }

    #[test]
    fn plain_and_rustyline_entries_have_no_times() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("h").to_string_lossy().to_string();
        std::fs::write(&path, "ls -l\n: 9:9;echo timed\necho plain\n").unwrap();
        assert_eq!(
            read_own_file_timed(&path),
            [
                (None, "ls -l".to_string()),
                (Some(9), "echo timed".to_string()),
                (None, "echo plain".to_string()),
            ]
        );
        let old = dir.path().join("old").to_string_lossy().to_string();
        std::fs::write(&old, "#V2\nls -l\n").unwrap();
        assert_eq!(read_own_file_timed(&old), [(None, "ls -l".to_string())]);
    }

    #[test]
    fn stamp_column_is_fixed_width_or_empty() {
        let _g = crate::zsh_test_guard();
        assert_eq!(stamp_column(None), "");
        let s = stamp_column(Some(0));
        assert_eq!(s.len(), 19);
        let b = s.as_bytes();
        assert_eq!(b[4], b'-');
        assert_eq!(b[7], b'-');
        assert_eq!(b[10], b' ');
        assert_eq!(b[13], b':');
        assert_eq!(b[16], b':');
    }

    #[test]
    fn events_and_words() {
        let _g = crate::zsh_test_guard();
        let h = vec!["print one two three".to_string()];
        assert_eq!(
            expand("echo !!\n", &h).unwrap(),
            "echo print one two three\n"
        );
        assert_eq!(expand("echo !:$ !:1\n", &h).unwrap(), "echo three one\n");
        assert_eq!(expand("echo !1:2-3\n", &h).unwrap(), "echo two three\n");
        assert_eq!(expand("echo '!!' a\\!b\n", &h).unwrap(), "echo '!!' a!b\n");
    }

    #[test]
    fn an_unclosed_brace_is_an_error_not_a_panic() {
        let _g = crate::zsh_test_guard();
        let h = vec!["echo hi".to_string()];
        assert_eq!(expand("echo !{", &h), Err("'}' expected".to_string()));
        assert_eq!(expand("echo !{\n", &h), Err("'}' expected".to_string()));
    }
}
