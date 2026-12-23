//! meowsh's own line editor (ZLE), driven through a pseudo-terminal.

use std::process::{Command, Stdio};
use tempfile::TempDir;

// Starts an interactive meowsh using ZLE with `zshrc`, types `input`
// and returns everything it wrote. A NUL in `input` is a short pause.
fn on_terminal(zshrc: &str, input: &str) -> String {
    on_terminal_env(zshrc, input, &[])
}

fn on_terminal_env(zshrc: &str, input: &str, env: &[(&str, &std::path::Path)]) -> String {
    use std::io::{Read, Write};
    use std::os::fd::FromRawFd;
    use std::os::unix::process::CommandExt;
    let home = TempDir::new().unwrap();
    std::fs::write(
        home.path().join(".zshrc"),
        format!(".term.extensions=( -query )\n{}", zshrc),
    )
    .unwrap();
    let (mut master, mut slave) = (0, 0);
    let mut ws = libc::winsize {
        ws_row: 10,
        ws_col: 60,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let ok = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws as *mut _ as _,
        )
    };
    assert_eq!(ok, 0, "openpty");
    let tty = |fd: i32| unsafe { Stdio::from_raw_fd(libc::dup(fd)) };
    let mut shell = Command::new(env!("CARGO_BIN_EXE_meowsh"));
    // The terminal's own session, so its keys send signals.
    unsafe {
        shell.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let mut child = shell
        .env("HOME", home.path())
        .env("TERM", "xterm")
        .envs(env.iter().map(|(k, v)| (*k, v.as_os_str())))
        .arg("-i")
        .stdin(tty(slave))
        .stdout(tty(slave))
        .stderr(tty(slave))
        .spawn()
        .unwrap();
    unsafe { libc::close(slave) };
    unsafe {
        let flags = libc::fcntl(master, libc::F_GETFL);
        libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut m = unsafe { std::fs::File::from_raw_fd(master) };
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let mut drain = |m: &mut std::fs::File, out: &mut Vec<u8>| {
        while let Ok(n) = m.read(&mut buf) {
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
    };
    let start = std::time::Instant::now();
    while start.elapsed() < std::time::Duration::from_secs(3) {
        drain(&mut m, &mut out);
        if !out.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    drain(&mut m, &mut out);
    for (i, part) in input.split('\0').enumerate() {
        // Output is read meanwhile: on macOS the shell waits for that
        // before it changes the terminal's modes.
        let pause = std::time::Instant::now();
        while i > 0 && pause.elapsed() < std::time::Duration::from_millis(400) {
            drain(&mut m, &mut out);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        m.write_all(part.as_bytes()).unwrap();
    }
    let sent = std::time::Instant::now();
    while sent.elapsed() < std::time::Duration::from_secs(5) {
        drain(&mut m, &mut out);
        if String::from_utf8_lossy(&out).contains("[B=") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    drain(&mut m, &mut out);
    let _ = child.kill();
    // On macOS even a killed shell stays until its last output is read.
    let killed = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        assert!(
            killed.elapsed() < std::time::Duration::from_secs(10),
            "the killed shell did not exit"
        );
        drain(&mut m, &mut out);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    drain(&mut m, &mut out);
    String::from_utf8_lossy(&out).into_owned()
}

const REPORT: &str = "KEYTIMEOUT=1\n\
report() { print -r \"[B=$BUFFER C=$CURSOR]\"; BUFFER=; zle accept-line }\n\
zle -N report\nbindkey '^X' report\nbindkey -a '^X' report\n";

#[test]
fn vi_change_command_edits_the_line() {
    let out = on_terminal(&format!("bindkey -v\n{}", REPORT), "goox\x1bcld\x18");
    assert!(out.contains("[B=good C=4]"), "output: {:?}", out);
}

// A numbered undo that reaches the start of the change list succeeds and
// leaves the line as the base for the next edit.
#[test]
fn numbered_undo_to_the_start_of_the_change_list() {
    let rc = "KEYTIMEOUT=1\n\
         rollback() { local n=$UNDO_CHANGE_NO; LBUFFER+=x; zle .undo $n; ret=$? }\n\
         zle -N rollback\nbindkey '^W' rollback\n\
         report() { print -r \"[B=$BUFFER C=$CURSOR R=$ret]\"; BUFFER=; zle accept-line }\n\
         zle -N report\nbindkey '^X' report\n";
    let out = on_terminal(rc, "a\x1f\x17b\x18");
    assert!(out.contains("[B=b C=1 R=0]"), "output: {:?}", out);
}

#[test]
fn widgets_see_and_set_the_buffer() {
    let rc = format!(
        "{}up() {{ LBUFFER=${{LBUFFER:u}} }}\nzle -N up\nbindkey '^U' up\n",
        REPORT
    );
    let out = on_terminal(&rc, "ab cd\x02\x02\x15\x18");
    assert!(out.contains("[B=AB cd C=3]"), "output: {:?}", out);
}

// zsh-autosuggestions accepts a suggestion by appending it to BUFFER and
// then running forward-char; the assignment must cancel the removable
// "/" left by completing a directory, or forward-char deletes it.
#[test]
fn assigning_buffer_keeps_a_completed_directory_slash() {
    let rc = format!(
        "{}dir() {{ compadd -q -S / Projects }}\n\
         zle -C dir complete-word dir\nbindkey '^I' dir\n\
         acc() {{ BUFFER=\"${{BUFFER}}Cairn\"; zle .forward-char }}\n\
         zle -N acc\nbindkey '^O' acc\n",
        REPORT
    );
    let out = on_terminal(&rc, "cd Proj\t\x0f\x18");
    assert!(
        out.contains("[B=cd Projects/Cairn C=13]"),
        "output: {:?}",
        out
    );
}

#[test]
fn zbeep_replaces_the_bell() {
    let rc = format!(
        "ZBEEP='<BEEP>'\nsetopt nobeep\nbindkey '^G' beep\n{}",
        REPORT
    );
    let out = on_terminal(&rc, "x\x07\x18");
    assert!(out.contains("<BEEP>"), "output: {:?}", out);
    assert!(out.contains("[B=x C=1]"), "output: {:?}", out);
}

#[test]
fn send_string_bindings_are_read_as_input() {
    let rc = format!("bindkey -s '^Y' 'foo'\n{}", REPORT);
    let out = on_terminal(&rc, "\x19\x18");
    assert!(out.contains("[B=foo C=3]"), "output: {:?}", out);
}

#[test]
fn inherited_fpath_is_preserved() {
    let out = Command::new(env!("CARGO_BIN_EXE_meowsh"))
        .env("FPATH", "/custom/zsh/funcs")
        .args(["-f", "-c", "print -r -- \"$FPATH\""])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout), "/custom/zsh/funcs\n");
}

#[test]
fn bracketed_paste_magic_quotes_pasted_url() {
    // Only runs when the host has zsh's contributed Zle functions installed.
    let probe = Command::new(env!("CARGO_BIN_EXE_meowsh"))
        .env_remove("FPATH")
        .args([
            "-f",
            "-c",
            "for d in $fpath; do [[ -e $d/url-quote-magic ]] && exit 0; done; exit 1",
        ])
        .status()
        .unwrap();
    if !probe.success() {
        return;
    }
    let rc = format!(
        "autoload -Uz bracketed-paste-magic url-quote-magic\n\
         zle -N bracketed-paste bracketed-paste-magic\n\
         zle -N self-insert url-quote-magic\n\
         {}",
        REPORT
    );
    let out = on_terminal(
        &rc,
        "yt-dlp \x1b[200~https://x.com/u/status/1?a=1&s=20\x1b[201~\x18",
    );
    assert!(
        out.contains(r"[B=yt-dlp https://x.com/u/status/1\?a\=1\&s\=20 C=44]"),
        "output: {:?}",
        out
    );
}

#[test]
fn zle_f_fd_handler_runs_while_waiting_for_input() {
    let rc = r#"KEYTIMEOUT=1
on_fd() {
    local sug
    IFS='' read -rd '' -u "$1" sug
    POSTDISPLAY="$sug"
    builtin exec {1}<&-
    zle -F "$1"
    zle -R
    print -r "[B=$BUFFER P=$POSTDISPLAY]"
    BUFFER=
    zle accept-line
}
start_async() {
    local fd
    builtin exec {fd}< <(print -rn -- "suggestion")
    zle -F "$fd" on_fd
}
zle -N start_async
bindkey '^A' start_async
"#;
    let out = on_terminal(rc, "ec\x01");
    assert!(out.contains("[B=ec P=suggestion]"), "output: {:?}", out);
}

#[test]
fn zle_r_draws_postdisplay_set_in_the_same_widget() {
    // zsh-autosuggestions sets POSTDISPLAY from a zle -F handler and calls
    // zle -R; no widget returns before the redraw.
    let rc = r#"
show() {
    POSTDISPLAY="GHOSTTEXT"
    zle -R
    POSTDISPLAY=
    print -r "[B=$BUFFER]"
    BUFFER=
    zle accept-line
}
zle -N show
bindkey '^A' show
"#;
    let out = on_terminal(rc, "ec\x01");
    let marker = out
        .find("[B=ec]")
        .unwrap_or_else(|| panic!("output: {:?}", out));
    assert!(out[..marker].contains("GHOSTTEXT"), "output: {:?}", out);
}

#[test]
fn zle_u_accepts_a_lone_dash_before_the_string() {
    // bracketed-paste-magic runs `zle -U - "$PASTED"`; zsh drops the `-`.
    let rc = r#"
push() {
    zle -U - "-x y"
}
zle -N push
bindkey '^A' push
"#;
    let out = on_terminal(rc, "echo \x01\r");
    assert!(!out.contains("too many arguments"), "output: {:?}", out);
    assert!(out.contains("-x y"), "output: {:?}", out);
}

// A compiled terminfo entry (term(5), legacy format) with only
// `colors` and foot's `setaf`.
fn terminfo_entry(name: &str, colours: i16) -> Vec<u8> {
    let setaf = "\x1b[%?%p1%'\x08'%<%t3%p1%d%e%p1%'\x10'%<%t9%p1%'\x08'%-%d%e38:5:%p1%d%;m\0";
    let (nums, strs) = (14i16, 361i16);
    let mut e = Vec::new();
    for h in [
        0o432,
        name.len() as i16 + 1,
        0,
        nums,
        strs,
        setaf.len() as i16,
    ] {
        e.extend_from_slice(&h.to_le_bytes());
    }
    e.extend_from_slice(name.as_bytes());
    e.push(0);
    if e.len() % 2 == 1 {
        e.push(0);
    }
    for i in 0..nums {
        e.extend_from_slice(&(if i == 13 { colours } else { -1 }).to_le_bytes());
    }
    for i in 0..strs {
        e.extend_from_slice(&(if i == 359 { 0i16 } else { -1 }).to_le_bytes());
    }
    e.extend_from_slice(setaf.as_bytes());
    e
}

#[test]
fn highlight_colours_come_from_terminfo() {
    // zsh-autosuggestions greys its suggestion with fg=8, which zsh only
    // draws when terminfo gives the terminal more than 8 colours.
    let ti = TempDir::new().unwrap();
    std::fs::create_dir(ti.path().join("m")).unwrap();
    std::fs::write(
        ti.path().join("m/meowterm"),
        terminfo_entry("meowterm", 256),
    )
    .unwrap();
    let rc = r#"
show() {
    POSTDISPLAY="GHOST"
    region_highlight=("P${#BUFFER} $(( ${#BUFFER} + 5 )) fg=8")
    zle -R
    print -r "[B=$BUFFER]"
    BUFFER=
    zle accept-line
}
zle -N show
bindkey '^A' show
"#;
    let out = on_terminal_env(
        rc,
        "ec\x01",
        &[
            ("TERMINFO", ti.path()),
            ("TERM", std::path::Path::new("meowterm")),
        ],
    );
    let marker = out
        .find("[B=ec]")
        .unwrap_or_else(|| panic!("output: {:?}", out));
    assert!(out[..marker].contains("\x1b[90mGHOST"), "output: {:?}", out);
}

#[test]
fn widgets_run_outside_the_toplevel_context() {
    // At the prompt no command is running, so a widget is just `shfunc`,
    // and one that is autoloaded there ends in `loadautofunc`: that is
    // what makes bracketed-paste-magic run on its first paste.
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("ctx"),
        "print -r \"[B=$zsh_eval_context]\"\nzle accept-line\n",
    )
    .unwrap();
    let rc = format!(
        "fpath=({})\nautoload -Uz ctx\nzle -N ctx\nbindkey '^X' ctx\n",
        dir.path().display()
    );
    let out = on_terminal(&rc, "\x18");
    assert!(out.contains("[B=shfunc loadautofunc]"), "output: {:?}", out);
    let rc = "precmd() { psvar=(\"$zsh_eval_context\") }\n\
              ctx() { print -r \"[B=$zsh_eval_context P=$psvar]\"; zle accept-line }\n\
              zle -N ctx\nbindkey '^X' ctx\n";
    let out = on_terminal(rc, "\x18");
    assert!(out.contains("[B=shfunc P=shfunc]"), "output: {:?}", out);
}

#[test]
fn wide_emoji_takes_two_columns() {
    // U+2B50 is two columns wide; counting it as one left the cursor a
    // column too far right after an autosuggestion ending in it.
    let rc = r#"
show() {
    POSTDISPLAY="⭐x"
    zle -R
    POSTDISPLAY=
    print -r "[B=$BUFFER]"
    BUFFER=
    zle accept-line
}
zle -N show
bindkey '^A' show
"#;
    let out = on_terminal_env(rc, "ec\x01", &[("LANG", std::path::Path::new("C.UTF-8"))]);
    let after = &out[out
        .find("⭐x")
        .unwrap_or_else(|| panic!("output: {:?}", out))
        + "⭐x".len()..];
    let back = after.chars().take_while(|&c| c == '\x08').count();
    assert_eq!(back, 3, "output: {:?}", out);
}

// No command runs after a blank line, so a ^Z typed before the next
// prompt is input: were it a suspend signal, the terminal would also
// throw away everything typed with it.
#[test]
fn suspend_key_typed_after_a_blank_line_is_kept() {
    let rc = "precmd() { sleep 1 }\n\
              show() { print -r \"[B=$BUFFER]\"; BUFFER=; zle accept-line }\n\
              zle -N show\nbindkey '^Zz' show\n";
    let out = on_terminal(rc, "\r\0ab\x1az");
    assert!(out.contains("[B=ab]"), "output: {:?}", out);
}

// Nor can builtins be suspended.
#[test]
fn suspend_key_typed_while_builtins_run_is_kept() {
    let rc = "busy() { float end=$((SECONDS + 1)); while (( SECONDS < end )) { : } }\n\
              typeset -F SECONDS\n\
              show() { print -r \"[B=$BUFFER]\"; BUFFER=; zle accept-line }\n\
              zle -N show\nbindkey '^Zz' show\n";
    let out = on_terminal(rc, "busy\r\0ab\x1az");
    assert!(out.contains("[B=ab]"), "output: {:?}", out);
}

#[test]
fn suspend_key_still_stops_a_program() {
    let rc = "check() { print -r -- \"[B=${(j:,:)${(@)${(@v)jobstates}%%:*}}]\" }\n";
    let out = on_terminal(rc, "sleep 30\r\0\x1a\0check\r");
    assert!(out.contains("[B=suspended]"), "output: {:?}", out);
}

#[test]
fn suspend_key_is_back_when_a_command_runs() {
    let rc = "check() { print -r -- \"[B=${${(M)${(f)\"$(stty -a)\"}:#*susp = ^Z*}:+yes}]\" }\n";
    let out = on_terminal(rc, "\r\0\r\0check\r");
    assert!(out.contains("[B=yes]"), "output: {:?}", out);
}

// The undo that takes the editor back to the line being typed has no
// change of its own to apply.
#[test]
fn undo_after_moving_through_history_keeps_the_shell() {
    for keys in ["abc\x1b[A\x1f", "abc\x1b[Ax\x1b[B\x18\x15"] {
        let out = on_terminal(REPORT, &format!("echo old\r\0{}\0\x18", keys));
        assert!(!out.contains("panicked"), "output: {:?}", out);
        assert!(out.contains("[B="), "output: {:?}", out);
    }
}

// `\eP` is bound, and also starts a terminal's reply. Once the reply is
// thrown away, Ctrl-C has nothing left of it to find.
#[test]
fn interrupt_after_a_terminal_reply_keeps_the_shell() {
    let rc = format!("{}bindkey -v '\\e[?' vi-cmd-mode\nbindkey -e\n", REPORT);
    let out = on_terminal(&rc, "\x1bP>|term(1)\x1b\\\0\x03\0ok\x18");
    assert!(!out.contains("panicked"), "output: {:?}", out);
    assert!(out.contains("[B=ok C=2]"), "output: {:?}", out);
    let rc = format!("{}bindkey '\\e[' beep\n", REPORT);
    let out = on_terminal(&rc, "\x1b[?62;4c\0\x03\0ok\x18");
    assert!(!out.contains("panicked"), "output: {:?}", out);
    assert!(out.contains("[B=ok C=2]"), "output: {:?}", out);
}

#[test]
fn read_s_hides_what_is_typed() {
    let rc = "show() { print -r -- \"[B=${#1} ${${(M)${(f)\"$(stty -a)\"}:#* echo *}:+on}]\" }\n";
    for read in [
        "read -s v",
        "read -s 'v?Password: '",
        "read -rs '?Password: '; v=$REPLY",
    ] {
        let out = on_terminal(rc, &format!("{}; show $v\r\0hunter2\r", read));
        assert!(!out.contains("hunter2"), "{}: {:?}", read, out);
        assert!(out.contains("[B=7 on]"), "{}: {:?}", read, out);
    }
    // Interrupted, it still turns the echo back on.
    let out = on_terminal(rc, "read -s v\r\0hun\x03\0show abc\r");
    assert!(!out.contains("hun"), "output: {:?}", out);
    assert!(out.contains("[B=3 on]"), "output: {:?}", out);
}
