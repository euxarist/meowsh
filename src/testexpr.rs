//! `test`, `[`, and `[[ ]]` evaluation.

use crate::expand::{expand_pattern, expand_string};
use crate::shell::builtin_err;
use crate::sys::err_line;
use std::ffi::CString;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

type TResult = Result<bool, String>;

// `-o` with an unknown option: an error (status 3) that `||` forgives.
const NO_OPTION: &str = "\u{3}no such option";

fn is_unary(op: &str) -> bool {
    matches!(
        op,
        "-b" | "-c"
            | "-d"
            | "-e"
            | "-f"
            | "-g"
            | "-h"
            | "-k"
            | "-L"
            | "-n"
            | "-p"
            | "-r"
            | "-s"
            | "-S"
            | "-t"
            | "-u"
            | "-w"
            | "-x"
            | "-z"
            | "-O"
            | "-G"
            | "-N"
            | "-a"
            | "-v"
            | "-o"
    )
}

fn is_binary(op: &str) -> bool {
    matches!(
        op,
        "=" | "=="
            | "!="
            | "<"
            | ">"
            | "-eq"
            | "-ne"
            | "-lt"
            | "-le"
            | "-gt"
            | "-ge"
            | "-nt"
            | "-ot"
            | "-ef"
            | "=~"
            | "-pcre-match"
    )
}

fn access(path: &str, mode: i32) -> bool {
    match CString::new(crate::shell::zstr_to_bytes(path)) {
        Ok(c) => crate::sys::access(&c, mode),
        Err(_) => false,
    }
}

fn unary(op: &str, arg: &str) -> TResult {
    let meta = || std::fs::metadata(crate::shell::os_path(arg));
    Ok(match op {
        "-n" => !arg.is_empty(),
        "-z" => arg.is_empty(),
        "-e" | "-a" => meta().is_ok(),
        "-f" => meta().map(|m| m.is_file()).unwrap_or(false),
        "-d" => meta().map(|m| m.is_dir()).unwrap_or(false),
        "-b" => meta()
            .map(|m| m.file_type().is_block_device())
            .unwrap_or(false),
        "-c" => meta()
            .map(|m| m.file_type().is_char_device())
            .unwrap_or(false),
        "-p" => meta().map(|m| m.file_type().is_fifo()).unwrap_or(false),
        "-S" => meta().map(|m| m.file_type().is_socket()).unwrap_or(false),
        "-h" | "-L" => std::fs::symlink_metadata(crate::shell::os_path(arg))
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false),
        "-s" => meta().map(|m| m.len() > 0).unwrap_or(false),
        "-g" => meta()
            .map(|m| m.permissions().mode() & 0o2000 != 0)
            .unwrap_or(false),
        "-u" => meta()
            .map(|m| m.permissions().mode() & 0o4000 != 0)
            .unwrap_or(false),
        "-k" => meta()
            .map(|m| m.permissions().mode() & 0o1000 != 0)
            .unwrap_or(false),
        "-r" => access(arg, libc::R_OK),
        "-w" => access(arg, libc::W_OK),
        "-x" => access(arg, libc::X_OK),
        "-O" => meta()
            .map(|m| m.uid() == crate::sys::geteuid())
            .unwrap_or(false),
        "-G" => meta()
            .map(|m| m.gid() == crate::sys::getegid())
            .unwrap_or(false),
        "-N" => meta()
            .map(|m| (m.mtime(), m.mtime_nsec()) >= (m.atime(), m.atime_nsec()))
            .unwrap_or(false),
        "-t" => {
            let fd: i32 = arg
                .trim()
                .parse()
                .map_err(|_| format!("{}: integer expression expected", arg))?;
            crate::sys::isatty(fd)
        }
        "-v" => var_is_set(arg),
        // -o option: whether the shell option is on.
        "-o" => match crate::options::resolve(arg) {
            Some((name, on)) => crate::options::is_set(name) == on,
            // zsh: an error (status 3) unless POSIX_BUILTINS.
            None if crate::options::is_set("posixbuiltins") || crate::exec::sh_emulation_pub() => {
                false
            }
            None => {
                crate::shell::shell_err(&format!("no such option: {}", arg));
                return Err(NO_OPTION.to_string());
            }
        },
        _ => return Err(format!("{}: unary operator expected", op)),
    })
}

// `-v name` or `-v name[subscript]`.
fn var_is_set(arg: &str) -> bool {
    let Some((name, sub)) = arg.strip_suffix(']').and_then(|a| a.split_once('[')) else {
        return crate::lexer::is_valid_name(arg) && crate::shell::var_exists(arg)
            || arg.chars().all(|c| c.is_ascii_digit()) && crate::shell::var_exists(arg);
    };
    // zsh: whatever `${+name[sub]}` says, for one subscript.
    if !crate::exec::sh_emulation_pub() {
        if sub.contains(']') || !crate::lexer::is_valid_name(name) {
            return false;
        }
        // A scalar's characters are not elements.
        if crate::shell::with_shell(|s| s.scalar(name).is_some()) {
            return false;
        }
        // (i)/(I) give an index: is there an element there?
        if (sub.starts_with("(i)") || sub.starts_with("(I)"))
            && crate::shell::with_shell(|s| s.array(name).is_some())
        {
            let len = crate::shell::with_shell(|s| s.array(name).map_or(0, |a| a.len()));
            return expand_string(&format!("${{{}}}", arg))
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .is_some_and(|k| k >= 1 && k <= len);
        }
        let set = crate::shell::without_assign_warnings(|| {
            crate::sys::with_stderr_silenced(|| expand_string(&format!("${{+{}}}", arg)))
        });
        return set.is_ok_and(|v| v == "1");
    }
    if let Some(v) = crate::shell::assoc_get(name, sub) {
        return !v.is_empty()
            || crate::shell::assoc_keys(name).is_some_and(|k| k.iter().any(|k| k == sub));
    }
    let Some(items) = crate::shell::with_shell(|s| s.array(name).cloned()) else {
        return false;
    };
    match crate::arith::eval(sub) {
        Ok(i) if i > 0 => (i as usize) <= items.len(),
        Ok(i) if i < 0 => i.unsigned_abs() as usize <= items.len(),
        _ => false,
    }
}

fn int(s: &str) -> Result<i64, String> {
    s.trim()
        .parse::<i64>()
        .map_err(|_| format!("{}: integer expression expected", s))
}

fn regex_match(s: &str, re: &str) -> TResult {
    let (Ok(cs), Ok(cre)) = (
        CString::new(crate::shell::zstr_to_bytes(s)),
        CString::new(crate::shell::zstr_to_bytes(re)),
    ) else {
        return Ok(false);
    };
    unsafe {
        let mut preg: libc::regex_t = std::mem::zeroed();
        if libc::regcomp(
            &mut preg,
            cre.as_ptr(),
            libc::REG_EXTENDED | libc::REG_NOSUB,
        ) != 0
        {
            return Err(format!("{}: invalid regular expression", re));
        }
        let r = libc::regexec(&preg, cs.as_ptr(), 0, std::ptr::null_mut(), 0);
        libc::regfree(&mut preg);
        Ok(r == 0)
    }
}

// Capturing groups in an extended regex: unescaped `(` outside `[...]`.
fn regex_groups(re: &str) -> usize {
    let c: Vec<char> = re.chars().collect();
    let (mut n, mut i, mut in_set) = (0, 0, false);
    while i < c.len() {
        match c[i] {
            '\\' => i += 1,
            '[' if !in_set => {
                in_set = true;
                // `[]...]` and `[^]...]`: a leading `]` is literal.
                if c.get(i + 1) == Some(&'^') {
                    i += 1;
                }
                if c.get(i + 1) == Some(&']') {
                    i += 1;
                }
            }
            ']' if in_set => in_set = false,
            '(' if !in_set => n += 1,
            _ => {}
        }
        i += 1;
    }
    n
}

// `[[ s =~ re ]]`: on a match, zsh sets $MATCH, $MBEGIN, $MEND and
// $match, $mbegin, $mend for the groups (1-based character offsets).
fn regex_match_set(s: &str, re: &str) -> TResult {
    let sb = crate::shell::zstr_to_bytes(s);
    let (Ok(cs), Ok(cre)) = (
        CString::new(sb.as_slice()),
        CString::new(crate::shell::zstr_to_bytes(re)),
    ) else {
        return Ok(false);
    };
    unsafe {
        let mut preg: libc::regex_t = std::mem::zeroed();
        if libc::regcomp(&mut preg, cre.as_ptr(), libc::REG_EXTENDED) != 0 {
            return Err(format!("failed to compile regex: {}", re));
        }
        let n = regex_groups(re) + 1;
        let mut m = vec![
            libc::regmatch_t {
                rm_so: -1,
                rm_eo: -1
            };
            n
        ];
        let r = libc::regexec(&preg, cs.as_ptr(), n, m.as_mut_ptr(), 0);
        libc::regfree(&mut preg);
        if r != 0 {
            return Ok(false);
        }
        let chars_to = |b: usize| crate::shell::bytes_to_zstr(&sb[..b]).chars().count();
        let part = |b: usize, e: usize| crate::shell::bytes_to_zstr(&sb[b..e]);
        let (b0, e0) = (m[0].rm_so as usize, m[0].rm_eo as usize);
        crate::shell::var_set("MATCH", &part(b0, e0), false);
        crate::shell::var_set("MBEGIN", &(chars_to(b0) + 1).to_string(), false);
        crate::shell::var_set("MEND", &chars_to(e0).to_string(), false);
        let (mut mt, mut mb, mut me) = (Vec::new(), Vec::new(), Vec::new());
        for g in &m[1..] {
            if g.rm_so < 0 {
                mt.push(String::new());
                mb.push("-1".to_string());
                me.push("-1".to_string());
            } else {
                let (b, e) = (g.rm_so as usize, g.rm_eo as usize);
                mt.push(part(b, e));
                mb.push((chars_to(b) + 1).to_string());
                me.push(chars_to(e).to_string());
            }
        }
        crate::shell::array_set("match", mt);
        crate::shell::array_set("mbegin", mb);
        crate::shell::array_set("mend", me);
        Ok(true)
    }
}

fn binary(a: &str, op: &str, b: &str) -> TResult {
    Ok(match op {
        "=" | "==" => a == b,
        "!=" => a != b,
        "<" => a < b,
        ">" => a > b,
        "-eq" => int(a)? == int(b)?,
        "-ne" => int(a)? != int(b)?,
        "-lt" => int(a)? < int(b)?,
        "-le" => int(a)? <= int(b)?,
        "-gt" => int(a)? > int(b)?,
        "-ge" => int(a)? >= int(b)?,
        "-nt" | "-ot" => {
            let ma = std::fs::metadata(crate::shell::os_path(a))
                .ok()
                .map(|m| (m.mtime(), m.mtime_nsec()));
            let mb = std::fs::metadata(crate::shell::os_path(b))
                .ok()
                .map(|m| (m.mtime(), m.mtime_nsec()));
            match (ma, mb) {
                (Some(x), Some(y)) => {
                    if op == "-nt" {
                        x > y
                    } else {
                        x < y
                    }
                }
                // zsh: a missing file makes either test false.
                (Some(_), None) => op == "-nt" && crate::exec::sh_emulation_pub(),
                (None, Some(_)) => op == "-ot" && crate::exec::sh_emulation_pub(),
                _ => false,
            }
        }
        "-ef" => match (
            std::fs::metadata(crate::shell::os_path(a)),
            std::fs::metadata(crate::shell::os_path(b)),
        ) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        },
        "=~" => regex_match(a, b)?,
        _ => return Err(format!("{}: binary operator expected", op)),
    })
}

// ---- test / [ --------------------------------------------------------------

struct TestParser<'a> {
    args: &'a [String],
    pos: usize,
    depth: usize,
}

// The deepest `!` / parenthesis nesting in a test expression. Past
// it the expression is an error instead of a stack overflow: the
// recursive descent below used to recurse once per `!`, so 20,000
// of them in `[[ ]]` aborted the shell.
const MAX_TEST_DEPTH: usize = 512;

impl TestParser<'_> {
    fn peek(&self) -> Option<&str> {
        self.args.get(self.pos).map(|s| s.as_str())
    }

    fn or(&mut self) -> TResult {
        let mut v = self.and()?;
        while self.peek() == Some("-o") {
            self.pos += 1;
            let r = self.and()?;
            v = v || r;
        }
        Ok(v)
    }

    fn and(&mut self) -> TResult {
        let mut v = self.not()?;
        while self.peek() == Some("-a") {
            self.pos += 1;
            let r = self.not()?;
            v = v && r;
        }
        Ok(v)
    }

    fn not(&mut self) -> TResult {
        if self.peek() == Some("!") && self.pos + 1 < self.args.len() {
            self.pos += 1;
            self.depth += 1;
            if self.depth > MAX_TEST_DEPTH {
                return Err("expression nested too deeply".to_string());
            }
            let v = self.not();
            self.depth -= 1;
            return Ok(!v?);
        }
        self.primary()
    }

    fn primary(&mut self) -> TResult {
        let Some(a) = self.peek().map(|s| s.to_string()) else {
            return Err("argument expected".to_string());
        };
        let rest = self.args.len() - self.pos;
        if a == "(" {
            self.pos += 1;
            self.depth += 1;
            if self.depth > MAX_TEST_DEPTH {
                return Err("expression nested too deeply".to_string());
            }
            let v = self.or();
            self.depth -= 1;
            let v = v?;
            if self.peek() != Some(")") {
                return Err("`)' expected".to_string());
            }
            self.pos += 1;
            return Ok(v);
        }
        if rest >= 3 && is_binary(&self.args[self.pos + 1]) {
            let (x, op, y) = (
                self.args[self.pos].clone(),
                self.args[self.pos + 1].clone(),
                self.args[self.pos + 2].clone(),
            );
            self.pos += 3;
            return binary(&x, &op, &y);
        }
        if rest >= 2 && is_unary(&a) {
            let arg = self.args[self.pos + 1].clone();
            self.pos += 2;
            return unary(&a, &arg);
        }
        self.pos += 1;
        Ok(!a.is_empty())
    }
}

fn eval_test(args: &[String]) -> TResult {
    let a: Vec<&str> = args.iter().map(|s| s.as_str()).collect();
    // POSIX: the meaning depends on the number of arguments.
    match a.len() {
        0 => Ok(false),
        1 => Ok(!a[0].is_empty()),
        2 => {
            if a[0] == "!" {
                Ok(a[1].is_empty())
            } else if is_unary(a[0]) {
                unary(a[0], a[1])
            } else {
                Err(format!("{}: unary operator expected", a[0]))
            }
        }
        3 => {
            if is_binary(a[1]) && a[1] != "=~" {
                binary(a[0], a[1], a[2])
            } else if a[1] == "-a" || a[1] == "-o" {
                let (x, y) = (!a[0].is_empty(), !a[2].is_empty());
                Ok(if a[1] == "-a" { x && y } else { x || y })
            } else if a[0] == "!" {
                Ok(!eval_test(&args[1..])?)
            } else if a[0] == "(" && a[2] == ")" {
                Ok(!a[1].is_empty())
            } else if is_unary(a[0]) && !crate::exec::sh_emulation_pub() {
                Err("too many arguments".to_string())
            } else {
                Err(format!("{}: binary operator expected", a[1]))
            }
        }
        4 if a[0] == "!" => Ok(!eval_test(&args[1..])?),
        4 if a[0] == "(" && a[3] == ")" => eval_test(&args[1..3]),
        _ => {
            let mut p = TestParser {
                args,
                pos: 0,
                depth: 0,
            };
            let v = p.or()?;
            if p.pos != args.len() {
                return Err(if crate::exec::sh_emulation_pub() {
                    format!("{}: too many arguments", args[p.pos])
                } else {
                    "too many arguments".to_string()
                });
            }
            Ok(v)
        }
    }
}

/// `test` and `[`. Returns 0 (true), 1 (false), or 2 (error).
pub fn builtin_test(words: &[String]) -> i32 {
    let name = words[0].as_str();
    let mut args = &words[1..];
    if name == "[" {
        if args.last().map(|s| s.as_str()) != Some("]") {
            err_line("meowsh: [: missing `]'");
            return 2;
        }
        args = &args[..args.len() - 1];
    }
    match eval_test(args) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            builtin_err(name, &e);
            2
        }
    }
}

// ---- [[ ]] -----------------------------------------------------------------

struct DbParser<'a> {
    toks: &'a [String],
    pos: usize,
    depth: usize,
}

fn exp(word: &str) -> Result<String, String> {
    // `(#q...)` forces filename generation for an operand.
    if word.ends_with(')') && word.contains("(#q") && crate::options::quick("extendedglob") {
        return crate::expand::expand_words(&[word.to_string()])
            .map(|w| w.join(" "))
            .map_err(|_| String::new());
    }
    expand_string(word).map_err(|_| String::new())
}

impl DbParser<'_> {
    fn peek(&self) -> Option<&str> {
        self.toks.get(self.pos).map(|s| s.as_str())
    }

    fn or(&mut self, run: bool) -> TResult {
        let mut v = self.and(run);
        while self.peek() == Some("||") {
            self.pos += 1;
            // An unknown `-o` option counts as false here.
            let left = match v {
                Err(e) if e == NO_OPTION => false,
                Err(e) => return Err(e),
                Ok(b) => b,
            };
            let r = self.and(run && !left)?;
            v = Ok(left || r);
        }
        v
    }

    fn and(&mut self, run: bool) -> TResult {
        let mut v = self.not(run)?;
        while self.peek() == Some("&&") {
            self.pos += 1;
            let r = self.not(run && v)?;
            v = v && r;
        }
        Ok(v)
    }

    fn not(&mut self, run: bool) -> TResult {
        if self.peek() == Some("!") {
            self.pos += 1;
            self.depth += 1;
            if self.depth > MAX_TEST_DEPTH {
                return Err("expression nested too deeply".to_string());
            }
            let v = self.not(run);
            self.depth -= 1;
            return Ok(!v?);
        }
        self.primary(run)
    }

    fn primary(&mut self, run: bool) -> TResult {
        let Some(t) = self.peek().map(|s| s.to_string()) else {
            return Err("unexpected end of expression".to_string());
        };
        if t == "(" {
            self.pos += 1;
            self.depth += 1;
            if self.depth > MAX_TEST_DEPTH {
                return Err("expression nested too deeply".to_string());
            }
            let v = self.or(run);
            self.depth -= 1;
            let v = v?;
            if self.peek() != Some(")") {
                return Err("expected `)'".to_string());
            }
            self.pos += 1;
            return Ok(v);
        }
        let next = self.toks.get(self.pos + 1).map(|s| s.as_str());
        if let Some(op) = next {
            if is_binary(op) && self.pos + 2 < self.toks.len() {
                let op = op.to_string();
                let lhs = self.toks[self.pos].clone();
                let mut rhs = self.toks[self.pos + 2].clone();
                self.pos += 3;
                // zsh: a pattern with groups, `== *.(a|b)`, arrives split
                // at the parentheses; rejoin the pieces.
                if matches!(op.as_str(), "=" | "==" | "!=") {
                    let mut depth = (rhs == "(") as i32;
                    while let Some(t) = self.toks.get(self.pos) {
                        if depth == 0 && t != "(" {
                            break;
                        }
                        depth += (t == "(") as i32 - (t == ")") as i32;
                        rhs.push_str(t);
                        self.pos += 1;
                        if depth == 0 {
                            // Text glued after the group, as in `(a|b)*`.
                            if let Some(t) = self.toks.get(self.pos) {
                                if !matches!(t.as_str(), "&&" | "||" | "(" | ")" | "]]") {
                                    rhs.push_str(t);
                                    self.pos += 1;
                                }
                            }
                        }
                    }
                    if depth != 0 {
                        return Err("expected `)'".to_string());
                    }
                }
                if !run {
                    return Ok(false);
                }
                let l = exp(&lhs)?;
                return match op.as_str() {
                    "=" | "==" | "!=" => {
                        let pat = expand_pattern(&rhs).map_err(|_| String::new())?;
                        if crate::pattern::Pattern::new(&pat).is_bad() {
                            return Err(format!("bad pattern: {}", pat));
                        }
                        let m = crate::pattern::matches(&pat, &l);
                        Ok(if op == "!=" { !m } else { m })
                    }
                    "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" => {
                        // zsh evaluates both sides as arithmetic.
                        let r = exp(&rhs)?;
                        let m = |t: &str| {
                            crate::arith::eval(t).map_err(|e| {
                                crate::shell::shell_err(&e);
                                String::new()
                            })
                        };
                        let (a, b) = (m(&l)?, m(&r)?);
                        Ok(match op.as_str() {
                            "-eq" => a == b,
                            "-ne" => a != b,
                            "-lt" => a < b,
                            "-le" => a <= b,
                            "-gt" => a > b,
                            _ => a >= b,
                        })
                    }
                    "=~" => {
                        if crate::options::is_set("rematchpcre") && crate::zpcre::is_available() {
                            crate::zpcre::cond_pcre_match(&l, &exp(&rhs)?)
                        } else {
                            regex_match_set(&l, &exp(&rhs)?)
                        }
                    }
                    "-pcre-match" => crate::zpcre::cond_pcre_match(&l, &exp(&rhs)?),
                    _ => binary(&l, &op, &exp(&rhs)?),
                };
            }
        }
        // The completion conditions from zsh/complete: -prefix, -suffix,
        // -after and -between take one or two operands.
        if let Some(name) = t
            .strip_prefix('-')
            .filter(|n| matches!(*n, "prefix" | "suffix" | "after" | "between"))
        {
            let mut args = Vec::new();
            let mut k = self.pos + 1;
            while args.len() < 2 {
                match self.toks.get(k) {
                    Some(x) if !matches!(x.as_str(), "&&" | "||" | ")") => {
                        args.push(x.clone());
                        k += 1;
                    }
                    _ => break,
                }
            }
            let fits = |n: usize| match name {
                "between" => n == 2,
                "after" => n == 1,
                _ => n >= 1,
            };
            if fits(args.len()) {
                if name == "after" {
                    args.truncate(1);
                }
                self.pos += 1 + args.len();
                if !run {
                    return Ok(false);
                }
                return match crate::zle::comp::complete::comp_cond(name, &args) {
                    Some(r) => Ok(r),
                    None => Err(format!("unknown condition: {}", t)),
                };
            }
        }
        // zsh: `-word arg` with an unknown -word is an unknown condition,
        // unless a module autoload (zmodload -ac) defines it.
        if t.starts_with('-')
            && t.len() > 1
            && !is_unary(&t)
            && next.is_some_and(|n| {
                !matches!(n, "&&" | "||" | ")" | "=" | "==" | "!=" | "<" | ">" | "=~")
                    && !is_binary(n)
            })
        {
            if let Some(Err(msg)) = crate::modules::autoload_feature(&format!("c:{}", &t[1..])) {
                if !msg.is_empty() {
                    crate::shell::shell_err(&msg);
                }
                // A failed autoload stops the command line, as in zsh.
                crate::exec::abort_command(2);
            }
            return Err(format!("unknown condition: {}", t));
        }
        if let Some(op) =
            next.filter(|n| n.starts_with('-') && n.len() > 1 && !is_binary(n) && !is_unary(n))
        {
            if self
                .toks
                .get(self.pos + 2)
                .is_some_and(|x| !matches!(x.as_str(), "&&" | "||" | ")"))
            {
                return Err(format!("unknown condition: {}", op));
            }
        }
        if is_unary(&t) && next.is_some() && !matches!(next, Some("&&") | Some("||") | Some(")")) {
            let arg = self.toks[self.pos + 1].clone();
            self.pos += 2;
            if !run {
                return Ok(false);
            }
            return unary(&t, &exp(&arg)?);
        }
        self.pos += 1;
        if !run {
            return Ok(false);
        }
        Ok(!exp(&t)?.is_empty())
    }
}

/// Evaluates `[[ ... ]]` from its raw words.
pub fn eval_dbracket(words: &[String]) -> i32 {
    let mut p = DbParser {
        toks: words,
        pos: 0,
        depth: 0,
    };
    let result = p.or(true).and_then(|v| {
        if p.pos != words.len() {
            Err(format!("syntax error near `{}'", words[p.pos]))
        } else {
            Ok(v)
        }
    });
    match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) if e == NO_OPTION => 3,
        Err(e) => {
            if !e.is_empty() {
                crate::shell::shell_err(&e);
            }
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(args: &[&str]) -> i32 {
        let mut w = vec!["test".to_string()];
        w.extend(args.iter().map(|s| s.to_string()));
        builtin_test(&w)
    }

    #[test]
    fn posix_argument_counts() {
        assert_eq!(t(&[]), 1);
        assert_eq!(t(&["x"]), 0);
        assert_eq!(t(&[""]), 1);
        assert_eq!(t(&["-n"]), 0);
        assert_eq!(t(&["!", ""]), 0);
        assert_eq!(t(&["a", "=", "a"]), 0);
        assert_eq!(t(&["!", "a", "=", "b"]), 0);
        assert_eq!(t(&["1", "-lt", "2", "-a", "x", "!=", "y"]), 0);
        assert_eq!(t(&["abc", "-eq", "1"]), 2);
    }
}
