#!/usr/bin/env bash
# Drive colour_ladder_probe.mjs: one fresh `node` per row.
#
# RE-RUNNING (the oracles under tests/golden/colour_*.txt are generated, not hand-written):
#   MAINLINE=/e/agent/doge-code-main bash tests/colour_ladder_probe.sh ladder \n#     < <(sed -n "s/^\([^#]*\)$//p" cases.txt)
#   bash tests/colour_ladder_probe.sh bytes
# `cases.txt` is the row list; the ladder rows this lane measured are inlined at the
# bottom of this file so the harness is self-contained. one FRESH node process per row (the detector's
# flagForceColor is a module-level `let`, and bun defines a Deno global that makes the
# detector sniff the wrong argv — so node, one process, per case).
#
# The probe is STAGED INTO MAINLINE because `import './node_modules/chalk/...'` resolves
# relative to the probe FILE, and a lane worktree has no node_modules at all.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
OUTDIR="${OUTDIR:-$HERE/golden}"
MAINLINE="${MAINLINE:-/e/agent/doge-code-main}"
MODE="${1:-ladder}"        # ladder | bytes
STAGED="$MAINLINE/.tmp-colour-r56-$MODE.mjs"
cp "$HERE/colour_ladder_probe.mjs" "$STAGED"

run() { # env-and-flag string -> one node process
  local envspec="$1" flags="$2"
  local args=()
  for pair in $envspec; do args+=("$pair"); done
  if [[ -n "$flags" ]]; then args+=("@@"); for f in $flags; do args+=("$f"); done; fi
  ( cd "$MAINLINE" && node "./$(basename "$STAGED")" "${args[@]}" 2>&1 | tail -1 )
}

if [[ "$MODE" == bytes ]]; then
  OUT="$OUTDIR/colour_bytes_oracle.txt"
  : > "$OUT"
  for lv in 0 1 2 3; do
    printf 'LEVEL=%s\t%s\n' "$lv" "$(run "LEVEL=$lv TTY=1" "")" >> "$OUT"
  done
else
  OUT="$OUTDIR/colour_ladder_oracle.txt"
  : > "$OUT"
  while IFS= read -r line; do
    [[ -z "$line" || "$line" == \#* ]] && continue
    envspec="${line%% //*}"
    flags="${line#* //}"
    [[ "$envspec" == "$line" ]] && flags=""
    printf '%s | %s\t%s\n' "$envspec" "$flags" "$(run "$envspec" "$flags")" >> "$OUT"
  done
fi
echo "-> $OUT"

# ---- rows measured by lane r56-colour (the `ladder` mode reads stdin) ----
# FORCE_COLOR=abc TTY=1
# NO_COLOR=1 FORCE_COLOR=abc TTY=1
# TERM=xterm-256color FORCE_COLOR=-1 TTY=1
# TERM=dumb FORCE_COLOR=abc TTY=1
# TMUX= TERM=xterm-kitty TTY=1
# TMUX=/tmp/t.1 TERM=xterm-kitty TTY=1
# TERM=xterm-kitty CLAUDE_CODE_TMUX_TRUECOLOR= TTY=1
# TERM=xterm-256color PLAT=win32 RELEASE=10.0.26100 TTY=1
# FORCE_COLOR=0 PLAT=win32 RELEASE=10.0.14931 TTY=1
# TERM=xterm-256color TTY=1 -- --no-color
# PLAT=win32 RELEASE=10.0.14931 TTY=1 --color=256
# FORCE_COLOR=1.9 TTY=1
# FORCE_COLOR= TTY=1
# FORCE_COLOR=-9 TTY=1
# CI= FORCE_COLOR=abc TTY=1
# TERM=dumb FORCE_COLOR=-1 TTY=1
