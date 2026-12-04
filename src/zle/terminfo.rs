//! Compiled terminfo entries: what ncurses' tigetflag(), tigetnum() and
//! tigetstr() (and the termcap emulation over them) give zsh's
//! zsh/terminfo and zsh/termcap modules.

#[path = "terminfo_names.rs"]
mod names;
use names::{BOOL_CAPS, NUM_CAPS, STR_CAPS};

/// A compiled terminfo entry (term(5): the legacy format and the
/// 32-bit-number one), with its extended capabilities.
#[derive(Default)]
pub struct Entry {
    bools: Vec<bool>,
    // A capability that is absent or cancelled is negative.
    nums: Vec<i32>,
    strs: Vec<Option<String>>,
    ext_bools: Vec<(String, bool)>,
    ext_nums: Vec<(String, i32)>,
    ext_strs: Vec<(String, Option<String>)>,
}

// One section of a compiled entry: the standard capabilities, or the
// extended ones that follow them.
struct Section {
    bools: Vec<bool>,
    nums: Vec<i32>,
    // Offsets into the string table; negative for absent and cancelled.
    offsets: Vec<i32>,
    table: Vec<u8>,
    end: usize,
}

fn read_section(
    data: &[u8],
    mut at: usize,
    num_size: usize,
    [bools, nums, offsets, table]: [usize; 4],
) -> Option<Section> {
    let short = |i: usize| -> Option<i32> {
        let b = data.get(i..i + 2)?;
        Some(i16::from_le_bytes([b[0], b[1]]) as i32)
    };
    let b = data.get(at..at + bools)?.iter().map(|&c| c == 1).collect();
    at += bools;
    at += at % 2;
    let mut n = Vec::with_capacity(nums);
    for k in 0..nums {
        let v = data.get(at + k * num_size..at + (k + 1) * num_size)?;
        n.push(if num_size == 2 {
            i16::from_le_bytes([v[0], v[1]]) as i32
        } else {
            i32::from_le_bytes([v[0], v[1], v[2], v[3]])
        });
    }
    at += nums * num_size;
    let o = (0..offsets)
        .map(|k| short(at + k * 2))
        .collect::<Option<Vec<i32>>>()?;
    at += offsets * 2;
    // A truncated table still gives the strings that are whole.
    let end = (at + table).min(data.len());
    Some(Section {
        bools: b,
        nums: n,
        offsets: o,
        table: data.get(at..end)?.to_vec(),
        end,
    })
}

// The NUL-terminated string at `off` of `table`, and where it ends.
fn table_str(table: &[u8], off: i32) -> Option<(String, usize)> {
    let s = table.get(usize::try_from(off).ok()?..)?;
    let len = s.iter().position(|&c| c == 0)?;
    Some((
        crate::shell::bytes_to_zstr(&s[..len]),
        off as usize + len + 1,
    ))
}

fn parse_terminfo(data: &[u8]) -> Option<Entry> {
    let short = |i: usize| -> Option<usize> {
        let b = data.get(i..i + 2)?;
        usize::try_from(i16::from_le_bytes([b[0], b[1]])).ok()
    };
    let num_size = match short(0)? {
        0o432 => 2,
        0o1036 => 4,
        _ => return None,
    };
    let names = short(2)?;
    let std = read_section(
        data,
        12 + names,
        num_size,
        [short(4)?, short(6)?, short(8)?, short(10)?],
    )?;
    let mut e = Entry {
        strs: std
            .offsets
            .iter()
            .map(|&o| table_str(&std.table, o).map(|(s, _)| s))
            .collect(),
        bools: std.bools,
        nums: std.nums,
        ..Entry::default()
    };
    // The extended section: its string table holds the values, then the
    // names of all three kinds, the names' offsets counting from the end
    // of the values.
    let at = std.end + std.end % 2;
    let ext = (|| {
        let [b, n, s] = [short(at)?, short(at + 2)?, short(at + 4)?];
        let sec = read_section(
            data,
            at + 10,
            num_size,
            [b, n, short(at + 6)?, short(at + 8)?],
        )?;
        let values = sec.offsets.get(..s)?;
        let names_at = values
            .iter()
            .filter_map(|&o| table_str(&sec.table, o).map(|(_, end)| end))
            .max()
            .unwrap_or(0);
        let names = sec
            .offsets
            .get(s..s + b + n + s)?
            .iter()
            .map(|&o| table_str(sec.table.get(names_at..)?, o).map(|(s, _)| s))
            .collect::<Option<Vec<String>>>()?;
        Some((sec, names, [b, n, s]))
    })();
    if let Some((sec, names, [b, n, s])) = ext {
        let mut names = names.into_iter();
        e.ext_bools = names.by_ref().take(b).zip(sec.bools).collect();
        e.ext_nums = names.by_ref().take(n).zip(sec.nums).collect();
        e.ext_strs = names
            .zip(
                sec.offsets[..s]
                    .iter()
                    .map(|&o| table_str(&sec.table, o).map(|(s, _)| s)),
            )
            .collect();
    }
    Some(e)
}

/// What a capability name holds, as ncurses' tigetflag(), tigetnum() and
/// tigetstr() tell zsh.
pub enum Cap {
    Flag(bool),
    Num(i32),
    Str(String),
}

impl Entry {
    pub fn read(path: &std::path::Path) -> Option<Entry> {
        parse_terminfo(&std::fs::read(path).ok()?)
    }

    pub fn num(&self, idx: usize) -> i32 {
        self.nums.get(idx).copied().unwrap_or(-1).max(-1)
    }

    pub fn string(&self, idx: usize) -> Option<String> {
        self.strs.get(idx).cloned().flatten()
    }

    // The standard capability at `idx` of each kind's table.
    fn std_cap(&self, kind: usize, idx: usize) -> Option<Cap> {
        match kind {
            0 => Some(Cap::Flag(self.bools.get(idx).copied().unwrap_or(false))),
            1 => Some(self.num(idx)).filter(|&n| n >= 0).map(Cap::Num),
            _ => self.string(idx).map(Cap::Str),
        }
    }

    /// A capability by terminfo name (`termcap` false) or termcap code.
    /// A number comes first, then a flag, then a string, as zsh asks.
    pub fn cap(&self, name: &str, termcap: bool) -> Option<Cap> {
        let tables: [&[(&str, &str)]; 3] = [&NUM_CAPS, &BOOL_CAPS, &STR_CAPS];
        for (kind, table) in [1, 0, 2].into_iter().zip(tables) {
            // Two capabilities can share a termcap code (`ML`): the one
            // the terminal has is the one meant.
            let mut found = table
                .iter()
                .enumerate()
                .filter(|(_, &(ti, tc))| if termcap { tc == name } else { ti == name })
                .map(|(idx, _)| self.std_cap(kind, idx))
                .peekable();
            if found.peek().is_some() {
                return found.flatten().next();
            }
        }
        // tgetent() knows the extended capabilities by the same names.
        if let Some(&(_, n)) = self.ext_nums.iter().find(|(k, _)| k == name) {
            return (n >= 0).then_some(Cap::Num(n));
        }
        if let Some(&(_, b)) = self.ext_bools.iter().find(|(k, _)| k == name) {
            return Some(Cap::Flag(b));
        }
        self.ext_strs
            .iter()
            .find(|(k, _)| k == name)
            .and_then(|(_, v)| v.clone())
            .map(Cap::Str)
    }

    // Every standard capability zsh's scan lists: all the flags, then the
    // numbers and strings the terminal has.
    pub fn entries(&self, termcap: bool) -> Vec<(String, String)> {
        let tables: [&[(&str, &str)]; 3] = [&BOOL_CAPS, &NUM_CAPS, &STR_CAPS];
        let mut out = Vec::new();
        for (kind, table) in tables.into_iter().enumerate() {
            for (idx, &(ti, tc)) in table.iter().enumerate() {
                if let Some(cap) = self.std_cap(kind, idx) {
                    out.push(((if termcap { tc } else { ti }).to_string(), cap.text()));
                }
            }
        }
        out
    }
}

impl Cap {
    pub fn text(self) -> String {
        match self {
            Cap::Flag(true) => "yes".to_string(),
            Cap::Flag(false) => "no".to_string(),
            Cap::Num(n) => n.to_string(),
            Cap::Str(s) => s,
        }
    }
}
