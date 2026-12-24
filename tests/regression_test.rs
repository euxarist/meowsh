//! Regression tests for the behavior fixed by the core rewrite. Each test
//! runs the shell non-interactively with a deadline, so a regression that
//! hangs fails instead of stalling the suite.

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Out {
    status: Option<i32>,
    signal: Option<i32>,
    stdout: String,
    stderr: String,
}

fn read_in_background(mut from: impl Read + Send + 'static) -> std::thread::JoinHandle<String> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = from.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    })
}

fn run_mode(emulate_sh: bool, args: &[&str], stdin: &str, cwd: Option<&std::path::Path>) -> Out {
    let home = TempDir::new().expect("tempdir for HOME");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_meowsh"));
    // Own process group, so a timeout can kill forked children that would
    // otherwise keep the output pipes open.
    cmd.process_group(0).env("HOME", home.path());
    if emulate_sh {
        // These are POSIX behaviors; zsh mode differs (no word splitting
        // of parameters, no-match errors).
        cmd.args(["--emulate", "sh"]);
    }
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn().expect("spawn meowsh");
    let mut input = child.stdin.take().unwrap();
    let data = stdin.as_bytes().to_vec();
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(&data);
    });
    // Read while the shell runs: a pipe can hold as little as a page, and a
    // shell blocked on a full one never exits.
    let stdout = read_in_background(child.stdout.take().unwrap());
    let stderr = read_in_background(child.stderr.take().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if child.try_wait().expect("try_wait").is_some() {
            break;
        }
        if Instant::now() > deadline {
            unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let status = child.wait().expect("wait meowsh");
    let _ = writer.join();
    use std::os::unix::process::ExitStatusExt;
    Out {
        status: status.code(),
        signal: status.signal(),
        stdout: stdout.join().expect("read stdout"),
        stderr: stderr.join().expect("read stderr"),
    }
}

fn sh(script: &str) -> Out {
    run(&["-c", script], "", None)
}

fn piped(script: &str) -> Out {
    run(&[], script, None)
}

// Crashes

#[test]
fn non_ascii_input_does_not_crash() {
    let o = sh("echo é 'ü' \"ß\"; echo -é");
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "é ü ß\n-é\n");
}

#[test]
fn arithmetic_overflow_does_not_crash() {
    let o = sh("echo $((9223372036854775807 + 1)) $((-9223372036854775807 - 1))");
    assert_eq!(o.signal, None);
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
}

#[test]
fn huge_subscript_assignment_errors_instead_of_aborting() {
    // Growing an array to a script-supplied subscript asked the
    // allocator for index * 24 bytes and aborted the process when it
    // refused: 2.4 GB for a[100000000]=x, 51 GB for a[2147483648]=x.
    // Every spelling of the assignment now refuses the subscript the
    // way a[0] already did: an error, exit 1, no signal.
    for script in [
        "a=(); a[100000000]=x",
        "a=(); a[2147483648]=x",
        "b=([200000000]=y)",
        "s=abc; s[2000000000,2000000000]=Z",
    ] {
        let o = zsh(script);
        assert_eq!(o.signal, None, "script: {}", script);
        assert_eq!(o.status, Some(1), "script: {}", script);
        assert!(
            o.stderr.contains("assignment to invalid subscript range"),
            "script: {} stderr: {}",
            script,
            o.stderr
        );
    }
    // Ordinary sparse assignments and splices still work.
    let o = zsh("a=(); a[1000]=x; echo ${#a} $a[1000]; s=abc; s[100,100]=Z; echo ${#s}");
    assert_eq!(o.stdout, "1000 x\n4\n", "stderr: {}", o.stderr);
}

#[test]
fn echo_of_a_million_plain_characters_completes() {
    // Escape decoding recounted the output's characters for every input
    // character, so a long escape-free argument never finished (the
    // harness deadline fails this test on the unfixed code).
    let o = zsh("x=${(l:1000000::x:)y}; echo -n \"$x\" | wc -c; echo -n 'a\\tb' | wc -c");
    assert_eq!(o.signal, None);
    // wc pads its counts with leading spaces on some systems (macOS),
    // so compare the numbers, not the raw lines.
    let counts: Vec<&str> = o.stdout.split_whitespace().collect();
    assert_eq!(
        counts,
        ["1000000", "3"],
        "stdout: {} stderr: {}",
        o.stdout,
        o.stderr
    );
}

#[test]
fn echo_decodes_its_own_escape_set_not_dollar_quote() {
    // echo used the $'...' decoder, so it decoded escapes zsh's echo
    // keeps literal (\" \' \? \E \M- \C-, octal with no leading
    // zero), read \0's value from the wrong digits, and kept \x and
    // \u literal where zsh emits a NUL. Byte exact, via od.
    let hex = |script: &str| -> String {
        zsh(&format!("{} | od -An -tx1 | tr -d \" \\n\"", script)).stdout
    };
    // Kept literal by zsh's echo.
    assert_eq!(hex("echo -n 'a\\\"b'"), "615c2262");
    assert_eq!(hex("echo -n 'a\\?b'"), "615c3f62");
    assert_eq!(hex("echo -n 'a\\Eb'"), "615c4562");
    assert_eq!(hex("echo -n 'a\\M-ab'"), "615c4d2d6162");
    assert_eq!(hex("echo -n 'a\\C-bb'"), "615c432d6262");
    assert_eq!(hex("echo -n 'a\\101b'"), "615c31303162");
    // \0 skips the zero and reads the number from what follows it:
    // hex after an x, otherwise octal the way zstrtol reads it, so
    // a character that is not part of the number stays in place.
    assert_eq!(hex("echo -n 'a\\0101Y'"), "614159");
    assert_eq!(hex("echo -n 'a\\0x'"), "6100");
    assert_eq!(hex("echo -n 'a\\0Y'"), "610059");
    assert_eq!(hex("echo -n 'a\\0x41b'"), "614162");
    assert_eq!(hex("echo -n 'a\\08'"), "610038");
    assert_eq!(hex("echo -n 'a\\0\\nb'"), "61000a62");
    assert_eq!(hex("echo -n 'a\\0 b'"), "610062");
    // \x and \u with no digits are a NUL.
    assert_eq!(hex("echo -n 'a\\x'"), "6100");
    assert_eq!(hex("echo -n 'a\\u'"), "6100");
    // The escapes echo does decode still decode, and an escaped
    // backslash before a c is not the \c cut.
    assert_eq!(hex("echo -n 'a\\x41b'"), "614162");
    assert_eq!(hex("echo -n 'a\\\\c'"), "615c63");
    assert_eq!(hex("echo 'a\\cb'"), "61");
}

#[test]
fn print_and_printf_escapes_follow_their_mode() {
    // getkeystring decoded \E in every mode and \M-/\C- in none, and
    // kept a digitless \x or \u literal in all of them. zsh: print
    // decodes \M-a to the byte 0xE1 and \C-b to 0x02, printf formats
    // and %b arguments keep \M-, \C- and \E literal, and a digitless
    // \x or \u is a NUL everywhere. Byte exact, via od.
    let hex = |script: &str| -> String {
        zsh(&format!("{} | od -An -tx1 | tr -d \" \\n\"", script)).stdout
    };
    assert_eq!(hex("print -n 'A\\M-aB'"), "41e142");
    assert_eq!(hex("print -n 'A\\C-bB'"), "410242");
    assert_eq!(hex("printf 'A\\EB'"), "415c4542");
    assert_eq!(hex("printf '%b' 'A\\EB'"), "415c4542");
    assert_eq!(hex("printf 'A\\xZB'"), "41005a42");
    assert_eq!(hex("printf '%b' 'A\\xZB'"), "41005a42");
    assert_eq!(hex("print -n 'A\\xZB'"), "41005a42");
    assert_eq!(hex("printf 'A\\uZB'"), "41005a42");
    // A %b argument reads \0 the echo way: the zero is skipped and
    // the number comes from what follows it, hex after an x.
    assert_eq!(hex("printf '%b' 'a\\0x'"), "6100");
    assert_eq!(hex("printf '%b' 'a\\0x41b'"), "614162");
}

#[test]
fn dollar_quote_digitless_hex_escapes_are_nul() {
    // $'\x' and $'\u' with no digits kept the literal text; zsh
    // makes them a NUL, like the other decoders. (\0 still consumes
    // its digits the $'...' way: $'\0xY' keeps the x.)
    let hex = |script: &str| -> String {
        zsh(&format!("{} | od -An -tx1 | tr -d \" \\n\"", script)).stdout
    };
    assert_eq!(hex("echo -n $'\\xY'"), "0059");
    assert_eq!(hex("echo -n $'\\uY'"), "0059");
    assert_eq!(hex("echo -n $'\\0xY'"), "007859");
    assert_eq!(hex("echo -n $'\\x41'"), "41");
}

#[test]
fn zsocket_rejects_a_non_numeric_fd_instead_of_using_fd_zero() {
    let o = sh("zmodload zsh/net/socket; zsocket -s garbage; echo rc=$?");
    assert_eq!(o.stdout, "rc=1\n", "stderr: {}", o.stderr);
    assert!(
        o.stderr.contains("invalid numerical argument"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn deeply_nested_compound_commands_are_a_parse_error_not_a_crash() {
    // Fed on stdin: the script is too long for one -c argument.
    let script = format!(
        "{}echo hi{}",
        "if true; then ".repeat(20000),
        "; fi".repeat(20000)
    );
    let o = piped(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    assert_ne!(o.status, Some(0));
    assert!(
        o.stderr.contains("nested too deeply"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn sysread_rejects_an_fd_that_overflows_i32() {
    let o = sh("zmodload zsh/system; sysread -i 4294967297 -s 1 x; echo rc=$?");
    assert_eq!(o.stdout, "rc=1\n", "stderr: {}", o.stderr);
    assert!(
        o.stderr.contains("integer expected"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn deeply_nested_arithmetic_is_an_error_not_a_crash() {
    let script = format!("echo $(( {}1{} ))", "(".repeat(50000), ")".repeat(50000));
    let o = sh(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    assert_eq!(o.status, Some(1));
    assert!(
        o.stderr.contains("nested too deeply"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn deeply_nested_parameter_expansion_is_an_error_not_a_crash() {
    let script = format!("echo {}x{}", "${".repeat(20000), "}".repeat(20000));
    let o = sh(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    assert_eq!(o.status, Some(1));
    assert!(
        o.stderr.contains("nested too deeply"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn self_referential_e_flag_expansion_is_an_error_not_a_crash() {
    // The (e) flag re-expands the value; a value that mentions itself
    // recursed without limit and aborted the shell.
    let o = sh("a='${(e)a}'; echo ${(e)a}");
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    assert_ne!(o.status, Some(0));
    assert!(
        o.stderr.contains("nested too deeply"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn moderate_nesting_still_works() {
    let script = format!(
        "{}echo hi{}",
        "if true; then ".repeat(200),
        "; fi".repeat(200)
    );
    let o = sh(&script);
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
    assert_eq!(o.stdout, "hi\n");
    let script = format!("echo $(( {}42{} ))", "(".repeat(200), ")".repeat(200));
    let o = sh(&script);
    assert_eq!(o.stdout, "42\n", "stderr: {}", o.stderr);
}

#[test]
fn arithmetic_division_by_zero_is_an_error() {
    let o = sh("echo $((1 / 0)); echo after");
    assert_eq!(o.signal, None);
    assert_ne!(o.status, Some(0));
    assert!(!o.stdout.contains("after"));
}

// Exit status

#[test]
fn command_string_exit_status_propagates() {
    assert_eq!(sh("false").status, Some(1));
    assert_eq!(sh("exit 7").status, Some(7));
    assert_eq!(sh("false; exit").status, Some(1));
}

#[test]
fn bang_negates_pipeline_status() {
    let o = sh("! true; echo $?; ! false; echo $?");
    assert_eq!(o.stdout, "1\n0\n");
}

#[test]
fn return_stops_the_function() {
    let o = sh("f() { echo a; return 3; echo b; }; f; echo $?");
    assert_eq!(o.stdout, "a\n3\n");
}

#[test]
fn not_found_and_not_executable_statuses() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("plain");
    std::fs::write(&file, "echo hi\n").unwrap();
    let o = sh(&format!(
        "no_such_command_xyz; echo $?; {}; echo $?",
        file.display()
    ));
    assert_eq!(o.stdout, "127\n126\n");
}

#[test]
fn piped_exit_does_not_print_logout() {
    let o = piped("echo hi\nexit 4\n");
    assert_eq!(o.status, Some(4));
    assert_eq!(o.stdout, "hi\n");
}

// Reading scripts

#[test]
fn piped_script_runs_multiline_compound_commands() {
    let o = piped("for i in 1 2; do\n  echo $i\ndone\nif true\nthen\n  echo yes\nfi\n");
    assert_eq!(o.stdout, "1\n2\nyes\n");
}

#[test]
fn piped_script_heredoc_body_is_data() {
    let o = piped("cat <<EOF\necho not run\nEOF\necho after\n");
    assert_eq!(o.stdout, "echo not run\nafter\n");
}

#[test]
fn read_shares_stdin_with_piped_script() {
    let o = piped("read line\nthis is data\necho \"got: $line\"\n");
    assert_eq!(o.stdout, "got: this is data\n");
}

#[test]
fn alias_applies_to_later_commands_in_same_string() {
    let o = sh("alias greet='echo hello'\ngreet world");
    assert_eq!(o.stdout, "hello world\n");
}

#[test]
fn script_file_gets_positional_parameters() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("s.sh");
    std::fs::write(&file, "echo \"$#:$1:$2\"\n").unwrap();
    let o = run(&[file.to_str().unwrap(), "a b", "c"], "", None);
    assert_eq!(o.stdout, "2:a b:c\n");
}

#[test]
fn large_heredoc_does_not_deadlock() {
    let body = "x".repeat(199) + "\n";
    let script = format!("wc -c <<EOF\n{}EOF\n", body.repeat(1000));
    let o = piped(&script);
    assert_eq!(o.stdout.trim(), "200000");
}

// Expansion

#[test]
fn unquoted_expansion_is_field_split() {
    let o = sh("x='a b  c'; for w in $x; do echo \"[$w]\"; done");
    assert_eq!(o.stdout, "[a]\n[b]\n[c]\n");
}

#[test]
fn ifs_non_whitespace_delimiters_keep_empty_fields() {
    let o = sh("IFS=:; x='a::b'; set -- $x; echo $#");
    assert_eq!(o.stdout, "3\n");
}

#[test]
fn quoted_at_keeps_each_parameter() {
    let o = sh("set -- 'a b' '' c; for w in \"$@\"; do echo \"[$w]\"; done; echo \"$*\"");
    assert_eq!(o.stdout, "[a b]\n[]\n[c]\na b  c\n");
}

#[test]
fn quoted_glob_and_tilde_stay_literal() {
    let dir = TempDir::new().unwrap();
    std::fs::write(dir.path().join("foo"), "").unwrap();
    let o = run(
        &["-c", "echo \"f*\" 'f*' f*; echo \"~\" '~'"],
        "",
        Some(dir.path()),
    );
    assert_eq!(o.stdout, "f* f* foo\n~ ~\n");
}

#[test]
fn dash_operator_distinguishes_empty_from_unset() {
    let o = sh("e=; echo \"[${e-def}] [${u-def}] [${e:-def}]\"");
    assert_eq!(o.stdout, "[] [def] [def]\n");
}

#[test]
fn arithmetic_precedence_and_associativity() {
    let o = sh("echo $((10-2-3)) $((2+3*4)) $((2**3**2)) $(( (1+2)*3 ))");
    assert_eq!(o.stdout, "5 14 512 9\n");
}

#[test]
fn command_substitution_strips_trailing_newlines_only() {
    let o = sh("x=$(printf 'a\\n\\nb\\n\\n'); echo \"[$x]\"");
    assert_eq!(o.stdout, "[a\n\nb]\n");
}

// Commands

#[test]
fn and_or_lists_are_left_associative() {
    let o = sh("false && echo a || echo b; true || echo c && echo d");
    assert_eq!(o.stdout, "b\nd\n");
}

#[test]
fn parentheses_run_in_a_subshell() {
    let o = sh("x=1; (x=2; cd /; exit 3); echo $? $x; pwd");
    let cwd = std::env::current_dir().unwrap();
    assert_eq!(o.stdout, format!("3 1\n{}\n", cwd.display()));
}

#[test]
fn redirections_apply_to_functions_and_groups() {
    let dir = TempDir::new().unwrap();
    let o = run(
        &[
            "-c",
            "f() { echo fn; } > f.out; f; { echo grp; } > g.out; cat f.out g.out",
        ],
        "",
        Some(dir.path()),
    );
    assert_eq!(o.stdout, "fn\ngrp\n");
}

#[test]
fn read_returns_failure_at_end_of_input() {
    let o = sh("printf 'a\\nb' | { while read l; do echo \"$l\"; done; echo \"end $l\"; }");
    assert_eq!(o.stdout, "a\nend b\n");
    let o = sh("read x < /dev/null; echo $?");
    assert_eq!(o.stdout, "1\n");
}

#[test]
fn only_exported_variables_reach_children() {
    let o = sh("x=1; export y=2; sh -c 'echo \"${x-unset} ${y-unset}\"'");
    assert_eq!(o.stdout, "unset 2\n");
}

#[test]
fn case_alternatives_and_fallthrough() {
    let o = sh("case b in a|b) echo ab;& c) echo c;; d) echo d;; esac");
    assert_eq!(o.stdout, "ab\nc\n");
}

#[test]
fn errexit_exceptions() {
    let o = sh("set -e; if false; then :; fi; false || true; ! true; false && true; echo alive; false; echo dead");
    assert_eq!(o.stdout, "alive\n");
    assert_eq!(o.status, Some(1));
}

#[test]
fn exec_and_command_builtins() {
    let o = sh("command -v echo; command echo hi; exec echo replaced; echo not reached");
    assert_eq!(o.stdout, "echo\nhi\nreplaced\n");
}

#[test]
fn wait_for_background_pid_returns_its_status() {
    let o = sh("(exit 5) & wait $!; echo $?");
    assert_eq!(o.stdout, "5\n");
}

// Signals

#[test]
fn exit_trap_runs() {
    let o = sh("trap 'echo bye' EXIT; echo hi");
    assert_eq!(o.stdout, "hi\nbye\n");
}

#[test]
fn script_dies_on_sigterm_and_sigint() {
    for sig in ["TERM", "INT"] {
        let o = sh(&format!("kill -{} $$; echo survived", sig));
        assert!(!o.stdout.contains("survived"), "{} was ignored", sig);
        assert!(o.signal.is_some(), "{} did not kill the shell", sig);
    }
}

fn run(args: &[&str], stdin: &str, cwd: Option<&std::path::Path>) -> Out {
    run_mode(true, args, stdin, cwd)
}

fn zsh(script: &str) -> Out {
    run_mode(false, &["-c", script], "", None)
}

#[test]
fn integer_params_take_base_from_arithmetic_expressions() {
    // zsh tracks the last base literal while parsing the arithmetic
    // expression, so (( r = 0x10 )) and typeset -i v=1+0x2 set the
    // output base even though the raw assignment text does not start
    // with it. Bases carry across comma-separated assignments in the
    // order zsh parses them.
    let o = zsh("integer r; (( r = 0x10 )); echo $r; \
         typeset -i v=1+0x2; echo $v; \
         integer a b; (( a = 10, b = 0x10 )); echo $a $b; \
         integer c d; (( c = 0x10, d = 10 )); echo $c $d; \
         typeset -i q; (( q = 2#101 )); echo $q");
    assert_eq!(
        o.stdout, "16#10\n16#3\n10 16#10\n16#10 16#A\n2#101\n",
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn trapped_signal_runs_action() {
    let o = sh("trap 'echo caught' USR1; kill -USR1 $$; echo after");
    assert_eq!(o.stdout, "caught\nafter\n");
}

#[test]
fn subshell_in_trap_can_run_traps() {
    let o = zsh(
        r#"zmodload zsh/system; trap '( trap "echo sub" USR1; kill -USR1 $sysparams[pid] )' USR2; kill -USR2 $$"#,
    );
    assert_eq!(o.stdout, "sub\n");
}

// Critical bug regressions

#[test]
fn invalid_typeset_base_ulimit_and_cd_zero_do_not_panic() {
    let o = zsh("typeset -i 1 x=5; echo $x; typeset -i 37 y=5; echo $y");
    assert!(o.signal.is_none());
    // zsh rejects the base and leaves the parameter unset.
    assert_eq!(o.stdout, "\n\n");

    let o = zsh("ulimit -N 999; echo $?");
    assert!(o.signal.is_none());
    assert_eq!(o.stdout, "1\n");

    let o = zsh("cd +0; cd -0; echo ok");
    assert!(o.signal.is_none());
    assert_eq!(o.stdout, "ok\n");
}

#[test]
fn expansion_and_arith_edge_cases_do_not_panic_or_loop() {
    let o = zsh("s=abc; echo ${s:1:9223372036854775807}");
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "bc\n");

    let o = zsh("s=abc; echo ${s[(n:-9223372036854775808)r]a}");
    assert!(o.signal.is_none());

    let o = zsh("s=abc; echo ${s[(n:-9223372036854775808)ra]}");
    assert!(o.signal.is_none());

    let o = zsh("x=y; y=1; echo ${${(P)x}[}");
    assert!(o.signal.is_none());
    assert_ne!(o.status, Some(0));

    let o = zsh("a='$a'; echo $(( [$a] 1 ))");
    assert!(o.signal.is_none());

    let o = zsh("echo ${999999999999999:=x}");
    assert!(o.signal.is_none());
    assert_ne!(o.status, Some(0));

    let o = zsh("x=a; : ${x:fs/a/aa/}; echo ok");
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "ok\n");

    let o = zsh("echo $(( (-9223372036854775807 - 1) ** 65 ))");
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "0\n");
}

#[test]
fn pattern_repeat_large_counts_do_not_overflow_or_hang() {
    let o = zsh(r#"setopt extendedglob; [[ a == a(#c18446744073709551615) ]]; echo $?"#);
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "1\n");

    let o = zsh(r#"setopt extendedglob; [[ "" == (a|)(#c1000000000000) ]]; echo $?"#);
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "0\n");
}

#[test]
fn eval_recursion_is_bounded() {
    let o = zsh(r#"x='eval "$x"'; eval "$x"; echo survived"#);
    assert!(o.signal.is_none());
    assert!(o.stdout.contains("survived"));
}

#[test]
fn closed_stdio_fds_work_in_pipelines_and_both_redir() {
    let o = zsh("exec 0<&-; echo hi | cat");
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "hi\n");

    let tmp = tempfile::TempDir::new().unwrap();
    let out = tmp.path().join("both.txt");
    let script = format!("exec 2>&-; echo hello >&{}", out.display());
    let o = zsh(&script);
    assert_eq!(o.status, Some(0));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "hello\n");
}

#[test]
fn multios_on_high_fd_does_not_deadlock() {
    let tmp = tempfile::TempDir::new().unwrap();
    let a = tmp.path().join("a");
    let b = tmp.path().join("b");
    let script = format!(
        "/usr/bin/true 10>{} 10>{}; echo done",
        a.display(),
        b.display()
    );
    let o = zsh(&script);
    assert_eq!(o.status, Some(0));
    assert_eq!(o.stdout, "done\n");
}

#[test]
fn zpty_child_does_not_run_parent_exit_trap() {
    let tmp = tempfile::TempDir::new().unwrap();
    let log = tmp.path().join("exit.log");
    let script = format!(
        "zmodload zsh/zpty; trap 'echo EXIT >> {}' EXIT; zpty p 'true'; zpty -w p ''; zpty -d p",
        log.display()
    );
    let o = zsh(&script);
    assert_eq!(o.status, Some(0));
    let lines: Vec<_> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(lines, vec!["EXIT"]);
}

#[test]
fn systell_rejects_fd_above_i32_max() {
    let o = zsh("zmodload zsh/system; echo $(( systell(4294967296) ))");
    assert!(o.signal.is_none());
    assert_ne!(o.status, Some(0));
}

// Differences from zsh found by running the same scripts through both.

fn zsh_in(dir: &std::path::Path, script: &str) -> Out {
    run_mode(false, &["-c", script], "", Some(dir))
}

#[test]
fn startup_parameters_have_zsh_defaults() {
    let o = zsh(
        "print $signals[1,3] $TMPPREFIX $KEYTIMEOUT $LISTMAX $HISTCHARS $OPTIND $FUNCNEST \
         $TRY_BLOCK_ERROR $#patchars; print -r -- $WORDCHARS; print ${+ZSH_NAME}",
    );
    assert_eq!(
        o.stdout,
        "EXIT HUP INT /tmp/zsh 40 100 !^# 1 500 -1 15\n*?_-.[]~=/&;!#$%^(){}<>\n1\n"
    );
}

#[test]
fn type_flag_describes_special_parameters() {
    let o = zsh(
        "print ${(t)?} ${(t)argv} ${(t)IFS} ${(t)options} ${(t)OPTIND} ${(t)funcstack}; \
         f() { local IFS=x; print ${(t)IFS} }; f",
    );
    assert_eq!(
        o.stdout,
        "integer-readonly-special array-special scalar-special \
         association-hide-hideval-special integer-special \
         array-readonly-hide-hideval-special\nscalar-local-special\n"
    );
}

#[test]
fn lineno_is_read_only() {
    let o = zsh("LINENO=5; print reached");
    assert_eq!(o.stdout, "");
    assert!(
        o.stderr.contains("read-only variable: LINENO"),
        "{}",
        o.stderr
    );
}

#[test]
fn nested_command_substitution_splits_into_words() {
    let o = zsh(
        "print ${$(print a b c)[2]} ${#$(print a b c)} ${(j:-:)$(print a b c)}; \
         print \"[${$(print a b c)[2]}]\"; x=${$(print 'a   b')}; print -r -- $x",
    );
    assert_eq!(o.stdout, "b 3 a-b-c\n[ ]\na b\n");
    // A non-blank separator keeps the empty words, as plain $(...) does.
    let o = zsh(
        "IFS=:; print ${#$(print a::b)} ${#$(print a:b:)} ${#$(print :a)}; \
         IFS=' :'; print ${#$(print 'a : b::c')}",
    );
    assert_eq!(o.stdout, "3 3 2\n4\n");
}

#[test]
fn zerr_trap_sees_the_failing_status() {
    let o = zsh("trap 'print err $?' ZERR; false; (exit 3); f() { return 4 }; f");
    assert_eq!(o.stdout, "err 1\nerr 3\nerr 4\n");
}

#[test]
fn err_return_ends_a_script_at_top_level() {
    let o = zsh("setopt errreturn; false; print after");
    assert_eq!(o.stdout, "");
    assert_eq!(o.status, Some(1));
}

#[test]
fn return_outside_a_function_leaves_the_shell() {
    let o = zsh("(return 3); print $?; return 7; print notreached");
    assert_eq!(o.stdout, "3\n");
    assert_eq!(o.status, Some(7));
    assert_eq!(o.stderr, "");
}

#[test]
fn exit_trap_context_names_where_the_shell_ended() {
    let trap = "trap 'print $ZSH_EVAL_CONTEXT' EXIT";
    // -c keeps its frame whether the string runs out or calls exit.
    assert_eq!(zsh(trap).stdout, "cmdarg:trap\n");
    assert_eq!(zsh(&format!("{}; exit", trap)).stdout, "cmdarg:trap\n");
    let tmp = TempDir::new().unwrap();
    let script = |body: &str| {
        let path = tmp.path().join("s");
        std::fs::write(&path, body).unwrap();
        run_mode(false, &[path.to_str().unwrap()], "", None).stdout
    };
    // A script that runs out has left the top level; one that exits has not.
    assert_eq!(script(&format!("{}\n", trap)), "trap\n");
    assert_eq!(script(&format!("{}\nexit\n", trap)), "toplevel:trap\n");
    // Standard input behaves like a script.
    assert_eq!(run_mode(false, &[], trap, None).stdout, "trap\n");
}

#[test]
fn integer_to_negative_power_is_real() {
    let o = zsh("print $(( 2 ** -2 )) $(( 2 ** 3 ))");
    assert_eq!(o.stdout, "0.25 8\n");
}

#[test]
fn floats_print_seventeen_significant_digits() {
    let o = zsh("print $(( 3.7 )) $(( 0.1 )) $(( 2.5 )) $(( 1e21 )) $(( 1.5e300 ))");
    assert_eq!(
        o.stdout,
        "3.7000000000000002 0.10000000000000001 2.5 1e+21 1.5000000000000001e+300\n"
    );
}

#[test]
fn oversized_integer_is_truncated_with_a_warning() {
    let o = zsh("print $(( 9223372036854775808 )) $(( 0xffffffffffffffff ))");
    assert_eq!(o.stdout, "922337203685477580 1152921504606846975\n");
    assert!(
        o.stderr.contains("number truncated after 18 digits"),
        "{}",
        o.stderr
    );
    assert!(
        o.stderr.contains("number truncated after 15 digits"),
        "{}",
        o.stderr
    );
}

#[test]
fn sort_flags_follow_zsh() {
    let o = zsh(
        "LC_ALL=C; a=(c B a 10 9 A b); print ${(o)a}; print ${(i)a}; print ${(Oi)a}; \
         print ${(n)a}; print ${(a)a}; print ${(Oa)a}",
    );
    assert_eq!(
        o.stdout,
        "10 9 A B a b c\n10 9 a A B b c\nc B b a A 9 10\n9 10 A B a b c\n\
         c B a 10 9 A b\nb A 9 10 a B c\n"
    );
}

#[test]
fn wait_for_a_pid_after_a_bare_wait() {
    let o = zsh("{ sleep 0.05; exit 2 } & pid=$!; wait; wait $pid; print $?");
    assert_eq!(o.stdout, "2\n");
    assert_eq!(o.stderr, "");
}

#[test]
fn key_and_value_flags_on_searched_hash_subscripts() {
    let o = zsh(
        "typeset -A h=(a 1 b 2 c 3); print ${(k)h[(I)[ab]]} / ${(v)h[(I)[ab]]} / \
         ${(kv)h[(I)[ab]]} / ${(kv)h[(R)[12]]} / ${(kv)h[(i)a]} / ${(k)h[(r)2]} / \
         ${(v)h[(i)a]}; arr=(apple banana cherry); print ${(k)arr[(r)b*]} ${arr[(r)b*]}",
    );
    assert_eq!(
        o.stdout,
        "a b / 1 2 / a 1 b 2 / a 1 b 2 / a 1 / b / 1\n2 banana\n"
    );
}

#[test]
fn length_of_a_default_word() {
    let o = zsh("set -- a b; print ${#:-abc} ${#:-} ${#} ${##}");
    assert_eq!(o.stdout, "3 0 2 1\n");
}

#[test]
fn options_hash_takes_any_spelling() {
    let o = zsh(
        "setopt NO_GLOB; print $options[glob] $options[noglob] $options[NO_GLOB]; \
         setopt glob; setopt -m 'hist*dups'; print $options[histignoredups] $options[histsavenodups]",
    );
    assert_eq!(o.stdout, "off on on\non on\n");
    assert_eq!(o.stderr, "");
}

#[test]
fn alias_listing_covers_global_aliases() {
    let o = zsh(
        "unalias -a; alias -g G=global; alias r=regular; alias -s x=suf; alias; alias -L; \
         alias +; alias -g; alias -s",
    );
    assert_eq!(
        o.stdout,
        "G=global\nr=regular\nalias -g G=global\nalias r=regular\nG\nr\nG=global\nx=suf\n"
    );
    assert_eq!(o.stderr, "");
}

#[test]
fn glob_qualifiers_see_links_unless_followed() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let tmp = TempDir::new().unwrap();
    let d = tmp.path();
    for (name, mode) in [("a", 0o600), ("b", 0o755)] {
        std::fs::write(d.join(name), "x").unwrap();
        std::fs::set_permissions(d.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
    }
    symlink("a", d.join("l")).unwrap();
    symlink("missing", d.join("bl")).unwrap();
    let o = zsh_in(
        d,
        "print *(.); print *(-.); print *(-@); print *(@x); print *(.L1) / *(l1)",
    );
    assert_eq!(o.stdout, "a b\na b l\nbl\nbl l\na b / a b bl l\n");
}

#[test]
fn word_split_flag_keeps_empty_fields() {
    let o = zsh(
        "IFS=:; x='a::b:'; set -- ${=x}; print $#; y=':a'; set -- ${=y}; print $#; \
         IFS=' :'; z='a : b::c'; set -- ${=z}; print $#",
    );
    assert_eq!(o.stdout, "4\n2\n4\n");
}

#[test]
fn printf_assigns_to_an_element() {
    let o = zsh("printf -v 'arr[2]' x; print $#arr; typeset -A h; printf -v 'h[k]' z; print $h[k]");
    assert_eq!(o.stdout, "2\nz\n");
}

#[test]
fn array_value_for_a_scalar_element_is_an_error() {
    let o = zsh("s=abc; s[1]=(); print $s");
    assert_eq!(o.stdout, "");
    assert!(
        o.stderr
            .contains("attempt to assign array value to non-array"),
        "{}",
        o.stderr
    );
}

#[test]
fn autoload_x_outside_a_function_is_refused() {
    let tmp = TempDir::new().unwrap();
    let script = tmp.path().join("s");
    std::fs::write(&script, "autoload -X\n").unwrap();
    let o = run_mode(false, &[script.to_str().unwrap()], "", None);
    assert_eq!(o.signal, None);
    assert_eq!(o.status, Some(1));
    assert!(o.stderr.contains("bad option(s)"), "{}", o.stderr);
    // Under -c zsh words it differently.
    let o = zsh("autoload -X");
    assert_eq!(o.status, Some(1));
    assert!(o.stderr.contains("bad autoload"), "{}", o.stderr);
}

#[test]
fn autoload_k_runs_the_file_then_the_function() {
    let tmp = TempDir::new().unwrap();
    std::fs::write(
        tmp.path().join("af"),
        "af() { print inner } ; print outer\n",
    )
    .unwrap();
    let o = zsh_in(
        tmp.path(),
        "fpath=(.); autoload -Uk af; functions af; af; af",
    );
    assert_eq!(
        o.stdout,
        "af () {\n\t# undefined\n\tbuiltin autoload -XUk\n}\nouter\ninner\ninner\n"
    );
}

#[test]
fn read_keys_need_a_terminal_or_a_descriptor() {
    let o = zsh("read -u0 -k 3 k <<<abcdef; print \"[$k]\"");
    assert_eq!(o.stdout, "[abc]\n");
}

#[test]
fn cd_rejects_three_arguments() {
    let o = zsh("cd /etc /usr /x");
    assert_eq!(o.status, Some(1));
    assert!(o.stderr.contains("too many arguments"), "{}", o.stderr);
}

#[test]
fn empty_pattern_replaces_before_each_character_only() {
    let o = zsh("x=abc; print ${x///X}");
    assert_eq!(o.stdout, "XaXbXc\n");
}

#[test]
fn brace_range_of_non_ascii_letters() {
    let o = zsh("LC_ALL=en_US.UTF-8; print {é..ë}");
    assert_eq!(o.stdout, "é ê ë\n");
    // With single-byte characters it is not a range of two characters.
    let o = zsh("LC_ALL=C; print {é..ë} {a..c}");
    assert_eq!(o.stdout, "{é..ë} a b c\n");
}

#[test]
fn tilde_number_names_a_directory_stack_entry() {
    let o = zsh("cd /tmp; pushd /usr >/dev/null; pushd /etc >/dev/null; \
         print ~0 ~1 ~2 ~+1 ~-0 ~-1 ~1/x; print ~9");
    assert_eq!(o.stdout, "/etc /usr /tmp /usr /tmp /usr /usr/x\n");
    assert!(
        o.stderr.contains("not enough directory stack entries."),
        "{}",
        o.stderr
    );
}

#[test]
fn print_columns_without_a_terminal_is_one_column() {
    let o = zsh("unset COLUMNS; print -c a b c");
    assert_eq!(o.stdout, "a\nb\nc\n");
}

#[test]
fn quoted_braced_expansion_ends_at_the_first_closing_brace() {
    // In double quotes and here-documents only `${` opens a brace.
    let o = zsh(r#"print -r -- "${:-a{b}c}" "${:-a{b}" ${:-a{b}c}"#);
    assert_eq!(o.stdout, "a{bc} a{b a{b}c\n");
    let o = zsh("cat <<E\n${:-a{b}c}\nE");
    assert_eq!(o.stdout, "a{bc}\n");
}

#[test]
fn backslash_brace_in_a_quoted_braced_expansion_is_a_brace() {
    let o = zsh(r#"x=1; print -r -- "${:-\${a\}}" "${x:+a\}b}" "${x/1/\}}" "${${:-a\}b}}""#);
    assert_eq!(o.stdout, "${a} a}b } a}b\n");
    let o = zsh("cat <<E\n${:-a\\}b}\nE");
    assert_eq!(o.stdout, "a}b\n");
    // Only at the level of that expansion: quotes inside it start over.
    let o = zsh(r#"print -r -- "a\}b" "${:-"a\}b"}" "${:-a\\}" "${:-a\{b}""#);
    assert_eq!(o.stdout, "a\\}b a\\}b a\\ a\\{b\n");
    let o = zsh(r#"typeset -A h; h[a}b]=1; print -r -- "${h[a\}b]}""#);
    assert_eq!(o.stdout, "1\n");
}

#[test]
fn brace_expansion_on_a_new_line_of_an_array_assignment() {
    // A `{` after a newline inside `name=( ... )` is not a brace group;
    // `_gcc` builds its option specs this way.
    let o = zsh("a=(q\n  {x,y}z\n); print -rl -- $a");
    assert_eq!(o.stdout, "q\nxz\nyz\n", "stderr: {}", o.stderr);
    let o = zsh("local -a a=(\n{x,y}z\n); print -rl -- $a");
    assert_eq!(o.stdout, "xz\nyz\n", "stderr: {}", o.stderr);
}

// A compiled terminfo entry (term(5), legacy format): `am` set and `bw`
// not, 256 `colors`, `cbt` and `cr` with `bel` absent between them, and
// the extended capabilities `XT` and `kUP5`.
fn terminfo_entry(name: &str) -> Vec<u8> {
    let shorts = |e: &mut Vec<u8>, v: &[i16]| {
        for s in v {
            e.extend_from_slice(&s.to_le_bytes());
        }
    };
    let table = b"\x1b[Z\0\r\0";
    let mut e = Vec::new();
    shorts(
        &mut e,
        &[0o432, name.len() as i16 + 1, 2, 14, 3, table.len() as i16],
    );
    e.extend_from_slice(name.as_bytes());
    e.extend_from_slice(&[0, 0, 1]);
    if e.len() % 2 == 1 {
        e.push(0);
    }
    let nums: Vec<i16> = (0..14).map(|i| if i == 13 { 256 } else { -1 }).collect();
    shorts(&mut e, &nums);
    shorts(&mut e, &[0, -1, 4]);
    e.extend_from_slice(table);
    if e.len() % 2 == 1 {
        e.push(0);
    }
    // One flag and one string, then the offsets of the string's value and
    // of both names.
    let ext = b"\x1b[1;5A\0XT\0kUP5\0";
    shorts(&mut e, &[1, 0, 1, 3, ext.len() as i16]);
    e.push(1);
    if e.len() % 2 == 1 {
        e.push(0);
    }
    shorts(&mut e, &[0, 0, 3]);
    e.extend_from_slice(ext);
    e
}

#[test]
fn terminfo_and_termcap_read_the_terminals_own_entry() {
    // oh-my-zsh binds its keys only when $terminfo has smkx and rmkx, so
    // every capability of the entry has to be there, not a fixed few.
    let ti = TempDir::new().unwrap();
    std::fs::create_dir(ti.path().join("m")).unwrap();
    std::fs::write(ti.path().join("m/meowterm"), terminfo_entry("meowterm")).unwrap();
    let setup = format!(
        "export TERMINFO={}; TERM=meowterm; zmodload zsh/terminfo zsh/termcap; ",
        ti.path().display()
    );
    let o = zsh(&format!(
        "{}{}",
        setup,
        r#"print -r -- $terminfo[am] $terminfo[bw] $terminfo[colors] ${(q)terminfo[cbt]} \
            ${+terminfo[bel]} ${+terminfo[nosuch]} ${(q)terminfo[kUP5]} $terminfo[XT]
        print -r -- $termcap[am] $termcap[bw] $termcap[Co] ${(q)termcap[bt]} ${+termcap[bl]}
        print -r -- ${(M)${(k)terminfo}:#(am|bw|colors|cbt|cr|bel|kUP5)}"#
    ));
    assert_eq!(
        o.stdout,
        "yes no 256 $'\\033'\\[Z 0 0 $'\\033'\\[1\\;5A yes\n\
         yes no 256 $'\\033'\\[Z 0\n\
         bw am colors cbt cr\n",
        "stderr: {}",
        o.stderr
    );
    let o = zsh(&format!(
        "{}{}",
        setup, "echoti cbt; echoti colors; echoti am; echoti bw; echotc bt; echoti bel"
    ));
    assert_eq!(o.stdout, "\x1b[Z256\nyes\nno\n\x1b[Z");
    assert!(
        o.stderr
            .contains("echoti:1: no such terminfo capability: bel"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn echoti_passes_every_parameter_to_the_capability() {
    let o = zsh("TERM=xterm; zmodload zsh/terminfo; echoti cup 4 9; echoti cuf 3");
    assert_eq!(o.stdout, "\x1b[5;10H\x1b[3C", "stderr: {}", o.stderr);
}

#[test]
fn an_autoloaded_function_first_runs_as_loadautofunc() {
    // Functions such as bracketed-paste-magic call themselves at the end
    // of their file only when $zsh_eval_context says they are being loaded.
    let dir = TempDir::new().unwrap();
    std::fs::write(
        dir.path().join("ctx"),
        "ctx() { print -r -- run $zsh_eval_context }\nprint -r -- load $zsh_eval_context\n",
    )
    .unwrap();
    let o = zsh(&format!(
        "fpath=({}); autoload -Uz ctx; ctx; ctx",
        dir.path().display()
    ));
    assert_eq!(
        o.stdout,
        "load cmdarg shfunc loadautofunc\nrun cmdarg shfunc\n"
    );
}

#[test]
fn an_empty_environment_still_gets_the_login_parameters() {
    // zsh sets and exports these itself; compaudit asks getent about
    // $LOGNAME and calls every completion directory insecure without it.
    let out = Command::new(env!("CARGO_BIN_EXE_meowsh"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .args([
            "-fc",
            r#"print -r -- ${(t)LOGNAME} ${(t)OLDPWD} $+TTY ${(t)SHLVL}
            [[ -n $HOME && -n $LOGNAME && $OLDPWD == $PWD ]] && print ok
            env | grep -c -E '^(HOME|LOGNAME|OLDPWD|_)='"#,
        ])
        .output()
        .expect("run meowsh");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "scalar-export scalar-export 1 integer-export-special\nok\n4\n",
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn only_one_digit_before_a_redirection_names_a_descriptor() {
    // zsh reads `15>&1` as the word 15 and a redirection of stdout.
    let out = run_mode(
        false,
        &["-fc", "echo hi 15>&1; echo b 9>/dev/null"],
        "",
        None,
    );
    assert_eq!(out.stdout, "hi 15\nb\n", "stderr: {}", out.stderr);
}

#[test]
fn zsh_files_builtins_load_on_request() {
    let dir = TempDir::new().expect("tempdir");
    let script = r#"
        whence -w zf_rm
        zmodload -F zsh/files b:zf_mkdir b:zf_rm b:zf_mv b:zf_ln b:zf_chmod
        whence -w zf_rm rm
        umask 022; zmodload zsh/stat
        zf_mkdir -p a/b/c && print made
        zf_mkdir a; print $?
        print one > a/b/f
        zf_ln -s f a/b/l && zf_mv a/b/f a/g && print moved
        zf_chmod 600 a/g; zstat +mode -o a/g
        zf_rm a; print $?
        zf_rm -rs a; print $? a(N)
        zf_rm -x; print $?
    "#;
    let out = run_mode(false, &["-fc", script], "", Some(dir.path()));
    assert_eq!(
        out.stdout, "zf_rm: none\nzf_rm: builtin\nrm: command\nmade\n1\nmoved\n0100600\n1\n0\n1\n",
        "stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr
            .contains("zf_mkdir:7: cannot make directory `a': File exists")
            && out.stderr.contains("zf_rm:11: a: Is a directory")
            && out.stderr.contains("zf_rm:13: bad option: -x"),
        "stderr: {}",
        out.stderr
    );
}

#[test]
fn zf_rm_asks_before_removing_a_read_only_file() {
    let dir = TempDir::new().expect("tempdir");
    let script = r#"
        zmodload zsh/files
        print x > ro; chmod 444 ro
        rm ro <<< n; [[ -e ro ]] && print kept
        rm ro <<< y; [[ -e ro ]] || print gone
    "#;
    let out = run_mode(false, &["-fc", script], "", Some(dir.path()));
    assert_eq!(out.stdout, "kept\ngone\n", "stderr: {}", out.stderr);
    assert_eq!(
        out.stderr,
        "rm: remove `ro', overriding mode 0444? rm: remove `ro', overriding mode 0444? "
    );
}

#[test]
fn zsocket_connects_two_descriptors_of_the_shell() {
    let dir = TempDir::new().expect("tempdir");
    let script = r#"
        zmodload zsh/net/socket
        zsocket -l s || exit 1
        l=$REPLY; print -r -- ${reply[2]} $(( l >= 10 ))
        zsocket -at $l; print "waiting $?"
        zsocket s; c=$REPLY
        zsocket -at $l; a=$REPLY; print "accepted $?"
        print -u $c hello; read -u $a x; print -r -- "got $x"
        zsocket -d 0 s; zsocket nowhere; zsocket -d 1 s
    "#;
    let out = run_mode(false, &["-fc", script], "", Some(dir.path()));
    assert_eq!(
        out.stdout, "s 1\nwaiting 1\naccepted 0\ngot hello\n",
        "stderr: {}",
        out.stderr
    );
    assert!(
        out.stderr
            .contains("zsocket:9: 0 is an invalid argument to -d")
            && out
                .stderr
                .contains("zsocket:9: connection failed: No such file or directory")
            && out
                .stderr
                .contains("zsocket:9: file descriptor 1 is in use by the shell"),
        "stderr: {}",
        out.stderr
    );
}

// Syntax the stock completion functions use (`_git`, `_darcs`,
// `_arch_namespace`, `_ldap_attributes`, `_perl_modules`, `_todo.sh`).
#[test]
fn completion_function_syntax_parses_as_in_zsh() {
    let script = r#"
        f() { case ($1) in (\(a\)) print paren;; (*) print other;; esac }
        f a
        w=x
        case $w; in x) print semi;; esac
        foreach c (a b); do print $c; done
        foreach c (c d) { print $c }
        a=(1 two;three
         4)
        print $#a $a
        b=( $( print -r -- $'it\'s "q"' ) )
        print -r -- $b
        pri=A
        print ${(#)$(( #pri + 1 ))}
        print "${$(( [#16] ##A ))##16\#}"
        print ${w:-$'q\'r'}
    "#;
    let out = run_mode(false, &["-fc", script], "", None);
    assert_eq!(
        out.stdout, "paren\nsemi\na\nb\nc\nd\n4 1 two three 4\nit's \"q\"\nB\n41\nx\n",
        "stderr: {}",
        out.stderr
    );
}

// Prompt escapes style text only as far as the terminal type can: not at
// all when it is unknown, and `dumb` has no style to give.
#[test]
fn prompt_styles_follow_the_terminal_type() {
    let script = r#"
        str='%B %S %U %1F %2K test %k %f %u %s %b'
        for 1 in xterm dumb not-a-real-terminal ''; do
            TERM=$1 print -Pr - $str | grep -q $'\e' && print -r - "$1 styled"
        done
    "#;
    let out = run_mode(false, &["-fc", script], "", None);
    assert_eq!(out.stdout, "xterm styled\n", "stderr: {}", out.stderr);
}

// A script file is read ahead in blocks. Line numbers, `-v` and aliases
// with a line in them come out as zsh has them reading line by line.
#[test]
fn script_file_read_in_blocks_keeps_line_numbers_and_verbose_echo() {
    let dir = TempDir::new().expect("tempdir");
    let script = r#"# leading comment
print line $LINENO
alias two=$'print one\nprint two-from-alias'
two
print line $LINENO
f() {
  print in f $LINENO
}
f
set -v
print verbose on
# a comment
if true; then
  print multi
fi
set +v
alias ll='print aliased'
ll; print after
cat <<EOT
heredoc $LINENO
EOT
print last $LINENO
# trailing comment
"#;
    std::fs::write(dir.path().join("s.zsh"), script).expect("write");
    let out = run_mode(false, &["-f", "s.zsh"], "", Some(dir.path()));
    assert_eq!(
        out.stdout,
        "line 2\none\ntwo-from-alias\nline 6\nin f 1\nverbose on\nmulti\naliased\nafter\n\
         heredoc 20\nlast 23\n",
        "stderr: {}",
        out.stderr
    );
    let echoed: String = script
        .lines()
        .take(16)
        .map(|l| format!("{}\n", l))
        .collect();
    let out = run_mode(false, &["-fv", "s.zsh"], "", Some(dir.path()));
    assert_eq!(out.stderr, echoed);
}

// A command longer than a block is read whole, and one line of standard
// input is still left for each command that reads it.
#[test]
fn script_command_longer_than_a_block_and_stdin_by_lines() {
    let dir = TempDir::new().expect("tempdir");
    let mut script = String::from("f() {\n");
    for i in 0..20000 {
        script.push_str(&format!("  x={}\n", i));
    }
    script.push_str("}\nf; print $x $LINENO\nprint 'unclosed\n");
    std::fs::write(dir.path().join("big.zsh"), &script).expect("write");
    let out = run_mode(false, &["-f", "big.zsh"], "", Some(dir.path()));
    assert_eq!(out.stdout, "19999 20003\n");
    assert_eq!(out.stderr, "big.zsh:20005: unmatched '\n");
    let out = run_mode(
        false,
        &["-f"],
        "print before\nread x\nthis line is data\nprint \"got: $x\"\n",
        Some(dir.path()),
    );
    assert_eq!(out.stdout, "before\ngot: this line is data\n");
}

// With LC_ALL=C a string is bytes: oh-my-zsh's URL encoder walks a path
// this way to report the directory to the terminal.
#[test]
fn c_locale_length_and_subscripts_count_bytes() {
    let o = zsh(
        "s='a⭐️'; f() { local i b LC_ALL=C; export LC_ALL; print ${#s}; \
         for ((i = 2; i <= ${#s}; i++)); do b=$s[i]; print -n $(( [##16] #b )) ''; done; \
         print; print $s[2,4] }; f; print ${#s} $s[2]; setopt nomultibyte; print ${#s}",
    );
    assert_eq!(o.stdout, "7\nE2 AD 90 EF B8 8F \n⭐\n3 ⭐\n7\n");
}

// Round 2 hardening: NO_CLOBBER decided on the opened fd.

#[test]
fn noclobber_still_refuses_and_clobber_empty_still_allows() {
    let dir = TempDir::new().expect("tempdir");
    std::fs::write(dir.path().join("full"), "data\n").unwrap();
    std::fs::write(dir.path().join("empty"), "").unwrap();
    let o = run_mode(
        false,
        &[
            "-c",
            "setopt noclobber; echo x > full; echo rc=$?; echo y > newfile; echo rc=$?",
        ],
        "",
        Some(dir.path()),
    );
    assert_eq!(o.stdout, "rc=1\nrc=0\n", "stderr: {}", o.stderr);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("full")).unwrap(),
        "data\n"
    );
    let o = run_mode(
        false,
        &[
            "-c",
            "setopt noclobber clobberempty; echo z > empty; echo rc=$?",
        ],
        "",
        Some(dir.path()),
    );
    assert_eq!(o.stdout, "rc=0\n", "stderr: {}", o.stderr);
    assert_eq!(
        std::fs::read_to_string(dir.path().join("empty")).unwrap(),
        "z\n"
    );
    // A dangling symlink makes the second open fail with ENOENT; zsh
    // still reports the exclusive create's EEXIST.
    std::os::unix::fs::symlink(dir.path().join("nowhere"), dir.path().join("dangle")).unwrap();
    let o = run_mode(
        false,
        &["-c", "setopt noclobber; echo x > dangle; echo rc=$?"],
        "",
        Some(dir.path()),
    );
    assert_eq!(o.stdout, "rc=1\n", "stderr: {}", o.stderr);
    assert!(
        o.stderr.contains("File exists: dangle"),
        "stderr: {}",
        o.stderr
    );
}

// Round 2 hardening: pattern and test-expression nesting, (#b) capture.

#[test]
fn deeply_nested_test_expression_errors_instead_of_aborting() {
    let script = format!("[[ {} x ]]", "! ".repeat(20_000));
    let o = sh(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    assert_ne!(o.status, Some(0));
    let script = format!("[[ {} x ]]", "( ".repeat(5_000));
    let o = sh(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    assert_ne!(o.status, Some(0));
}

#[test]
fn deeply_nested_pattern_group_is_bad_not_fatal() {
    let script = format!(
        "setopt extendedglob; [[ abc = {}a{} ]]",
        "(".repeat(20_000),
        ")".repeat(20_000)
    );
    let o = zsh(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
    let script = format!("setopt extendedglob; [[ a = a{} ]]", "#".repeat(20_000));
    let o = zsh(&script);
    assert_eq!(o.signal, None, "stderr: {}", o.stderr);
}

#[test]
fn capture_group_over_a_long_repeat_stays_fast_and_correct() {
    let o = zsh("setopt extendedglob; x=$(printf 'a%.0s' {1..5000}); \
         [[ $x = (#b)(a)# ]]; echo rc=$? mend=$mend[1]");
    assert_eq!(o.signal, None);
    assert_eq!(o.stdout, "rc=0 mend=5000\n", "stderr: {}", o.stderr);
    let o = zsh("setopt extendedglob; [[ hello = (#b)(h(el)lo) ]]; \
         echo $match[1] $match[2] $mbegin[2] $mend[2]");
    assert_eq!(o.stdout, "hello el 2 3\n", "stderr: {}", o.stderr);
}

#[test]
fn capture_group_survives_a_long_literal_prefix() {
    let o = zsh("setopt extendedglob; x=${(l:600::x:)}; \
         [[ ${x}abc = (#b)${x}(abc) ]]; echo rc=$? m=$match[1] e=$mend[1]");
    assert_eq!(o.stdout, "rc=0 m=abc e=603\n", "stderr: {}", o.stderr);
}

#[test]
fn capture_group_over_a_very_long_repeat() {
    // 8,208 characters crosses the 8,192 table threshold; 513
    // repetitions crosses the capture depth cap, so the long-span walk
    // must stay iterative too.
    let o = zsh("setopt extendedglob; x=$(printf 'a%.0s' {1..8208}); \
         [[ $x = (#b)(aaaaaaaaaaaaaaaa)# ]]; echo rc=$? mend=$mend[1]");
    assert_eq!(o.signal, None);
    assert_eq!(o.stdout, "rc=0 mend=8208\n", "stderr: {}", o.stderr);
}

// Round 2 hardening: brace expansion product and `:F:` count caps.

#[test]
fn brace_expansion_product_is_capped() {
    let groups = "{a,b}".repeat(17);
    let script = format!("a=({}); echo unreachable", groups);
    let o = zsh(&script);
    assert_eq!(o.signal, None);
    assert_ne!(o.status, Some(0), "stdout: {}", o.stdout);
    assert!(o.stderr.contains("too many fields"), "stderr: {}", o.stderr);
    // A moderate product still expands in full.
    let groups = "{a,b}".repeat(10);
    let script = format!("a=({}); echo $#a", groups);
    let o = zsh(&script);
    assert_eq!(o.stdout, "1024\n", "stderr: {}", o.stderr);
}

#[test]
fn f_modifier_repeat_count_is_capped() {
    let o = zsh("x=abc; echo ${x:F:2000000000:h}");
    assert_eq!(o.signal, None);
    assert_eq!(o.stdout, ".\n", "stderr: {}", o.stderr);
    let o = zsh("x=abc; echo ${x:F:3:t}");
    assert_eq!(o.stdout, "abc\n", "stderr: {}", o.stderr);
}

#[test]
fn brace_expansion_budget_is_shared_across_parameter_fields() {
    // The budget is for the whole word: three array fields each expanding
    // to 65,536 fields must not multiply past the cap.
    let script = format!("a=({{1..3}}); echo ${{^a}}{}", "{a,b}".repeat(16));
    let o = zsh(&script);
    assert_eq!(o.signal, None);
    assert_ne!(o.status, Some(0), "stdout: {}", o.stdout);
    assert!(o.stderr.contains("too many fields"), "stderr: {}", o.stderr);
    let script = format!("a=({{1..2}}); echo ${{^a}}{}", "{a,b}".repeat(2));
    let o = zsh(&script);
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
    assert_eq!(
        o.stdout.split_whitespace().count(),
        8,
        "stdout: {}",
        o.stdout
    );
}

// Round 2 hardening: `sysread -s` size cap.

#[test]
fn sysread_rejects_an_oversized_read_instead_of_allocating_it() {
    let o = sh("zmodload zsh/system; sysread -s 2000000000 x </dev/null; echo rc=$?");
    assert_eq!(o.signal, None);
    assert_eq!(o.stdout, "rc=1\n", "stderr: {}", o.stderr);
    assert!(
        o.stderr.contains("read size too large"),
        "stderr: {}",
        o.stderr
    );
    // Ordinary sizes still work.
    let o = run(
        &[
            "-c",
            "zmodload zsh/system; sysread -s 100 x; echo rc=$? x=$x",
        ],
        "hello\n",
        None,
    );
    assert!(o.stdout.starts_with("rc=0 x=hello"), "stdout: {}", o.stdout);
}

// Round 2 hardening: parsing one long command was quadratic.

#[test]
fn one_command_with_many_words_parses_in_linear_time() {
    let dir = TempDir::new().expect("tempdir");
    let mut script = String::from("echo");
    for _ in 0..40_000 {
        script.push_str(" w");
    }
    script.push_str(" | wc -w\n");
    std::fs::write(dir.path().join("words.zsh"), &script).expect("write");
    let o = run(&["words.zsh"], "", Some(dir.path()));
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
    assert_eq!(o.stdout.trim(), "40000", "stdout: {}", o.stdout);
}

#[test]
fn many_words_inside_command_substitution_with_case() {
    let mut inner = String::from("echo a");
    for _ in 0..2_000 {
        inner.push_str(" a");
    }
    let script = format!(
        "x=$({}; case b in b) echo hit;; esac); echo $x | tr ' ' '\\n' | tail -1",
        inner
    );
    let o = sh(&script);
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
    assert!(o.stdout.ends_with("hit\n"), "stdout: {}", o.stdout);
}

#[test]
fn multi_name_function_definition_still_works() {
    let o = sh("aa bb () { echo made; }; aa; bb");
    assert_eq!(o.stdout, "made\nmade\n", "stderr: {}", o.stderr);
}

// Round 2 hardening: `**` components multiplied directory walks.

#[test]
fn many_recursive_glob_segments_stay_fast_and_unique() {
    let dir = TempDir::new().expect("tempdir");
    // Branching 2, depth 6: 127 directories, one file at the bottom of
    // each branch path. Twenty `**` segments over this tree took over
    // 30 s before the fix and about half a second after it.
    fn build(base: &std::path::Path, depth: usize) {
        if depth == 0 {
            std::fs::write(base.join("f"), "x").expect("write f");
            return;
        }
        for name in ["a", "b"] {
            let q = base.join(name);
            std::fs::create_dir(&q).expect("mkdir");
            build(&q, depth - 1);
        }
    }
    build(dir.path(), 6);
    let pat = std::iter::repeat_n("**", 20).collect::<Vec<_>>().join("/");
    let script = format!("echo {}/f | wc -w; echo {}/f", pat, pat);
    let o = run(&["-c", &script], "", Some(dir.path()));
    assert_eq!(o.status, Some(0), "stderr: {}", o.stderr);
    let mut lines = o.stdout.lines();
    assert_eq!(
        lines.next().map(str::trim),
        Some("64"),
        "stdout: {}",
        o.stdout
    );
    // Each file appears exactly once in the second expansion.
    let files: Vec<&str> = lines.flat_map(|l| l.split_whitespace()).collect();
    assert_eq!(files.len(), 64, "stdout: {}", o.stdout);
    let mut sorted = files.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), 64, "duplicates in: {}", o.stdout);
}

#[test]
fn echo_lone_dash_is_an_option_terminator() {
    // zsh: a lone `-` ends option parsing wherever it appears among
    // leading options; only the first `-` is consumed.
    let o = zsh("echo -; echo - x; echo - -; echo -n -; echo END; \
         echo -e - x; echo - -n x");
    assert_eq!(o.stdout, "\nx\n-\nEND\nx\n-n x\n");
}

#[test]
fn command_subst_redirect_with_pipe_is_not_the_file_form() {
    // `$(<file)` is the file form only for a lone filename. With a
    // pipe after it, zsh runs an ordinary command substitution whose
    // first command is a bare redirection, and meowsh used to print a
    // spurious "no such file" error naming the whole pipeline instead.
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("data.txt");
    std::fs::write(&file, "hello world\n").unwrap();
    let f = file.to_str().unwrap();
    let o = zsh(&format!(
        "x=$(< {f} | head -c 3); echo len=${{#x}}; y=$(< {f}); echo val=$y"
    ));
    assert_eq!(o.stdout, "len=3\nval=hello world\n");
    assert!(!o.stderr.contains("No such file"), "stderr: {}", o.stderr);
}

#[test]
fn fc_list_beyond_history_is_an_error() {
    // zsh: listing an event that does not exist is "no such event";
    // a range whose first event does not exist is "no events in that
    // range", status 1 in both cases.
    let o = zsh("fc -l; echo rc=$?");
    assert!(o.stdout.contains("rc=1"), "got: {}", o.stdout);
    assert!(
        o.stderr.contains("no such event: 1"),
        "stderr: {}",
        o.stderr
    );
    let o = zsh("fc -l 1; echo rc=$?");
    assert!(o.stdout.contains("rc=1"), "got: {}", o.stdout);
    assert!(
        o.stderr.contains("no such event: 1"),
        "stderr: {}",
        o.stderr
    );
    let o = zsh("fc -l 1 99; echo rc=$?");
    assert!(o.stdout.contains("rc=1"), "got: {}", o.stdout);
    assert!(
        o.stderr.contains("no events in that range"),
        "stderr: {}",
        o.stderr
    );
}

#[test]
fn integer_params_take_the_base_of_a_based_assignment() {
    // zsh: `typeset -i n=0x1F` prints back as 16#1F, the base sticks
    // across later plain assignments, a declared base is not
    // overridden, and a leading zero alone sets no base.
    let o = zsh("typeset -i n=0x1F; echo $n; n=255; echo $n; \
         typeset -i b=2#101; echo $b; \
         typeset -i8 o; o=0x1F; echo $o; \
         typeset -i p=010; echo $p");
    assert_eq!(o.stdout, "16#1F\n16#FF\n2#101\n8#37\n10\n");
}

#[test]
fn arith_error_says_invalid_character() {
    let o = zsh("echo $(( 1 @ 2 ))");
    assert!(
        o.stderr.contains("invalid character"),
        "stderr: {}",
        o.stderr
    );
}
