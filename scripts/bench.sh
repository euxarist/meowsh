#!/usr/bin/env bash
# Benchmarks meowsh against zsh: startup, script execution, and loading
# oh-my-zsh, powerlevel10k and starship. Prints a Markdown table.
#
# Usage:
#     scripts/bench.sh [--zsh PATH] [--meowsh PATH] [--min-runs N] [CASE...]
#
# Needs hyperfine and git; the starship case is skipped without starship.
# The frameworks are fetched at fixed commits into target/bench, and every
# run gets an empty environment and its own $HOME, so the numbers do not
# depend on the user's own shell configuration.
#
# The single-quoted text below is zsh code and Markdown, not bash.
# shellcheck disable=SC2016
set -euo pipefail

OMZ_REPO=https://github.com/ohmyzsh/ohmyzsh
OMZ_REV=f8277e5043302a15094bedffcaca48e497fbcbac
P10K_REPO=https://github.com/romkatv/powerlevel10k
P10K_REV=50a35cc8d9f1488d18fb8aea6cddcfc31189cc9f

root=$(cd "$(dirname "$0")/.." && pwd)
zsh=$(command -v zsh || true)
meowsh=$root/target/release/meowsh
min_runs=20
cases=()

while [ $# -gt 0 ]; do
    case $1 in
        --zsh) zsh=$2; shift 2 ;;
        --meowsh) meowsh=$2; shift 2 ;;
        --min-runs) min_runs=$2; shift 2 ;;
        -h|--help) sed -n '2,11p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "bench.sh: unknown option $1" >&2; exit 2 ;;
        *) cases+=("$1"); shift ;;
    esac
done

for tool in hyperfine git; do
    command -v "$tool" >/dev/null || { echo "bench.sh: $tool not found" >&2; exit 1; }
done
[ -x "$zsh" ] || { echo "bench.sh: zsh not found (use --zsh PATH)" >&2; exit 1; }
[ -x "$meowsh" ] || {
    echo "bench.sh: $meowsh not found (cargo build --release, or --meowsh PATH)" >&2
    exit 1
}

work=$root/target/bench
mkdir -p "$work"

# A checkout of one commit, fetched once.
fetch() {
    local dir=$work/$1 repo=$2 rev=$3
    if [ "$(git -C "$dir" rev-parse HEAD 2>/dev/null)" != "$rev" ]; then
        rm -rf "$dir"
        git init -q "$dir"
        git -C "$dir" fetch -q --depth 1 "$repo" "$rev"
        git -C "$dir" -c advice.detachedHead=false checkout -q FETCH_HEAD
    fi
}

# Each shell gets its own copy of a configuration, so they do not share
# completion dumps or caches.
config() {
    local name=$1 rc=$2 sh
    for sh in zsh meowsh; do
        rm -rf "${work:?}/home/$name/$sh"
        mkdir -p "$work/home/$name/$sh"
        printf '%s\n' "$rc" > "$work/home/$name/$sh/.zshrc"
    done
}

script() {
    mkdir -p "$work/scripts"
    cat > "$work/scripts/$1.zsh"
}

# The command line for one shell: an empty environment, no global
# startup files.
cmd() {
    local sh=$1 home=$2
    shift 2
    printf 'env -i HOME=%s ZDOTDIR=%s PATH=%s TERM=xterm-256color LANG=C.UTF-8 %s -d' \
        "$home" "$home" "$PATH" "$sh"
    printf ' %s' "$@"
}

rows=()

# bench NAME LABEL HOME-NAME ARGS...: times both shells on the same
# arguments after checking that they exit 0 with the same output.
bench() {
    local name=$1 label=$2 home=$3
    shift 3
    if [ ${#cases[@]} -gt 0 ] && [[ " ${cases[*]} " != *" $name "* ]]; then
        return
    fi
    local zcmd mcmd zout mout note=
    zcmd=$(cmd "$zsh" "$work/home/$home/zsh" "$@")
    mcmd=$(cmd "$meowsh" "$work/home/$home/meowsh" "$@")
    # Twice: the first run of a framework writes its caches.
    (cd "$work" && $zcmd >/dev/null 2>&1 </dev/null) || true
    (cd "$work" && $mcmd >/dev/null 2>&1 </dev/null) || true
    if ! zout=$(cd "$work" && $zcmd 2>"$work/zsh.err" </dev/null); then
        echo "bench.sh: $name: zsh failed: $(head -n 3 "$work/zsh.err")" >&2
        exit 1
    fi
    if ! mout=$(cd "$work" && $mcmd 2>"$work/meowsh.err" </dev/null); then
        echo "bench.sh: $name: meowsh failed: $(head -n 3 "$work/meowsh.err")" >&2
        exit 1
    fi
    if [ "$zout" != "$mout" ]; then
        echo "bench.sh: $name: the shells print different output" >&2
        exit 1
    fi
    if [ -s "$work/meowsh.err" ] && [ ! -s "$work/zsh.err" ]; then
        note=" [^err]"
        echo "bench.sh: $name: meowsh writes to stderr:" >&2
        head -n 5 "$work/meowsh.err" >&2
    fi
    (cd "$work" && hyperfine -N --warmup 5 --min-runs "$min_runs" --style none \
        --input null --export-csv "$work/$name.csv" -n zsh "$zcmd" -n meowsh "$mcmd") \
        >/dev/null 2>&1
    # The columns are named `mean` and `stddev` before hyperfine 2.
    rows+=("$(awk -F, -v label="$label$note" '
        NR == 1 {
            for (i = 1; i <= NF; i++) {
                if ($i == "mean" || $i == "time_wall_clock_mean") mc = i
                if ($i == "stddev" || $i == "time_wall_clock_stddev") sc = i
            }
        }
        $1 == "zsh" { z = $mc; zs = $sc }
        $1 == "meowsh" { m = $mc; ms = $sc }
        END {
            printf "| %s | %.1f ± %.1f | %.1f ± %.1f | %.2f |",
                label, z * 1000, zs * 1000, m * 1000, ms * 1000, m / z
        }' "$work/$name.csv")")
    echo "bench.sh: $name done" >&2
}

fetch ohmyzsh "$OMZ_REPO" "$OMZ_REV"
fetch powerlevel10k "$P10K_REPO" "$P10K_REV"

config empty ''
# ZSH_DISABLE_COMPFIX: the checkout's permissions are not what is measured.
config omz "ZSH=$work/ohmyzsh
ZSH_THEME=robbyrussell
ZSH_DISABLE_COMPFIX=true
zstyle ':omz:update' mode disabled
plugins=(git)
source \$ZSH/oh-my-zsh.sh"
# No gitstatus: it would download a binary on first use.
config p10k "POWERLEVEL9K_DISABLE_GITSTATUS=true
POWERLEVEL9K_DISABLE_CONFIGURATION_WIZARD=true
source $work/powerlevel10k/config/p10k-lean.zsh
source $work/powerlevel10k/powerlevel10k.zsh-theme"
config starship 'eval "$(starship init zsh)"'

script loop <<'EOF'
integer i s=0
for ((i = 0; i < 300000; i++)); do
  ((s += i % 7))
done
print $s
EOF

script strings <<'EOF'
integer i n=0
local x='the quick brown fox jumps over the lazy dog' y
local -a words
for ((i = 0; i < 30000; i++)); do
  y=${x//o/0}
  y=${(U)y}
  words=(${=y})
  y=${(j:-:)words[2,-2]}
  ((n += ${#y} + ${#words}))
  [[ $y == *QUICK* ]] && ((n++))
done
print $n
EOF

script functions <<'EOF'
fib() {
  if (($1 < 2)); then
    REPLY=$1
  else
    fib $(($1 - 1)); local a=$REPLY
    fib $(($1 - 2)); REPLY=$((a + REPLY))
  fi
}
fib 21
print $REPLY
EOF

script arrays <<'EOF'
integer i n=0
local -a a
local -A h
for ((i = 0; i < 20000; i++)); do
  a+=($i)
  h[k$((i % 500))]=$i
done
a=(${(On)a})
for i in $a[1,2000]; do
  ((n += i + ${#h[k$((i % 500))]}))
done
print $n ${#a} ${#h}
EOF

script glob <<EOF
integer i n=0
local -a f
for ((i = 0; i < 30; i++)); do
  f=($work/ohmyzsh/**/*.zsh(N.))
  ((n += \${#f}))
  f=($work/ohmyzsh/plugins/*/*(N:t:r))
done
print \$n \${#f}
EOF

script subst <<'EOF'
integer i n=0
local x
for ((i = 0; i < 2000; i++)); do
  x=$(print $i)
  ((n += x))
done
print $n
EOF

script external <<'EOF'
integer i
for ((i = 0; i < 1000; i++)); do
  /bin/true
done
print $i
EOF

script read <<'EOF'
integer n=0
local a b
print -l {1..40000}' some text' > lines.$$
while read -r a b; do
  ((n += a))
done < lines.$$
rm -f lines.$$
print $n
EOF

bench startup 'Startup, no startup files (`-f -c exit`)' empty -f -c exit
bench interactive 'Interactive startup, empty `.zshrc` (`-i -c exit`)' empty -i -c exit
for s in loop strings functions arrays glob subst external read; do
    case $s in
        loop) label='Script: arithmetic loop, 300k iterations' ;;
        strings) label='Script: parameter expansion, 30k iterations' ;;
        functions) label='Script: recursive function calls, `fib 21`' ;;
        arrays) label='Script: array and hash updates, 20k elements' ;;
        glob) label='Script: recursive globbing, 30 passes' ;;
        subst) label='Script: 2000 command substitutions' ;;
        external) label='Script: 1000 external commands' ;;
        read) label='Script: `read` loop over 40k lines' ;;
    esac
    bench "$s" "$label" empty -f "$work/scripts/$s.zsh"
done
bench omz 'oh-my-zsh, `git` plugin, load (`-i -c exit`)' omz -i -c exit
bench p10k 'powerlevel10k, lean style, load (`-i -c exit`)' p10k -i -c exit
if command -v starship >/dev/null; then
    bench starship 'starship, load (`-i -c exit`)' starship -i -c exit
else
    echo "bench.sh: starship not found, skipping that case" >&2
fi

echo "| Case | zsh (ms) | meowsh (ms) | meowsh / zsh |"
echo "| --- | ---: | ---: | ---: |"
printf '%s\n' "${rows[@]}"
echo
if [[ "${rows[*]}" == *'[^err]'* ]]; then
    echo "[^err]: meowsh printed errors that zsh did not; see the notes below."
    echo
fi
cpu=$(sed -n 's/^model name[^:]*: //p' /proc/cpuinfo 2>/dev/null | head -n 1)
[ -n "$cpu" ] || cpu=$(sysctl -n machdep.cpu.brand_string 2>/dev/null || echo unknown)
echo "- zsh: $("$zsh" --version)"
echo "- meowsh: $(git -C "$root" describe --always --dirty 2>/dev/null || echo unknown)"
echo "- machine: $cpu, $(uname -sr)"
echo "- hyperfine $(hyperfine --version | cut -d' ' -f2): at least $min_runs runs after 5 warmups, mean ± standard deviation"
