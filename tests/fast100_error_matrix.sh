#!/usr/bin/env bash
# Re-run the W6 error matrix (docs/rust-rewrite/fast100/ERROR_MATRIX.md).
#
#   tests/fast100_error_matrix.sh rust
#   tests/fast100_error_matrix.sh legacy
#
# Override the binary with W6_BIN (a Rust exe, or a bootstrap-entry.ts path for
# legacy). Defaults: E:/cargo-target-verify/debug/codeness.exe and the repo's
# src/bootstrap-entry.ts via bun.
#
# One TSV line per case: id, argv, rc, stdout bytes, stderr bytes, first 400 B
# of each stream (newlines -> `|`). Every run gets a fresh cwd, a fresh
# CODENESS_CONFIG_DIR/CLAUDE_CONFIG_DIR, a dead loopback provider and no
# credentials, so nothing reaches a real service.
#
# The legacy side needs the git-bash variable or it exits 1 before parsing
# argv. `-p`/no-TTY cases stay BLOCKED: in an empty cwd legacy exits 0 with no
# output; from the repo root it hangs (see ERROR_MATRIX.md §1 and feature-diff
# D4), so neither result is an oracle.

set -u
MODE="${1:-rust}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="${2:-E:/cargo-target-verify/debug/codeness.exe}"
if [ "$MODE" = legacy ]; then
  BIN="bun run ${2:-$ROOT/src/bootstrap-entry.ts}"
fi
SCRATCH="$(mktemp -d "${TMPDIR:-/tmp}/w6-matrix.XXXXXX")"

# id<TAB>argv. Keep this list in sync with the tables in ERROR_MATRIX.md.
CASES=$(cat <<'EOF'
A1	agents --bogus
A2	agents --setting-sources
A3	agents --setting-sources bogus
A4	agents extra
A5	agents --setting-sources user
B1	auth --bogus
B2	auth badverb
B3	auth login --email
B4	auth login --sso --console
B5	auth status --json --text
B6	auth status
B7	auth logout
C1	doctor --bogus
C2	doctor extra
C3	doctor
D1	install --bogus
D2	install stable extra
D3	install nosuchversion
D4	install
E1	mcp --bogus
E2	mcp badverb
E3	mcp add
E4	mcp add foo
E5	mcp add foo bar --transport bogus
E6	mcp add foo bar --scope bogus
E7	mcp remove
E8	mcp remove nosuch --scope bogus
E9	mcp get nosuchserver
E10	mcp list
E11	mcp add-json foo badjson
E12	mcp add-json foo {}
E13	mcp add-json
E14	mcp get
E15	mcp add foo bar -- npx my-server
F1	plugin --bogus
F2	plugin badverb
F3	plugin enable
F4	plugin install
F5	plugin install --scope bogus foo
F6	plugin list extra
F7	plugin list --available
F8	plugin validate
F9	plugin validate nosuchdir
F10	plugin disable
F11	plugin disable --all foo
F12	plugin uninstall nosuchplugin
F13	plugin enable nosuchplugin
F14	plugins list
F15	plugin marketplace add
F16	plugin marketplace remove
F17	plugin marketplace update nosuchname
F18	plugin update nosuchplugin
F19	plugin disable --scope bogus foo
F20	plugin list --json
G1	setup-token --bogus
G2	setup-token extra
G3	setup-token
H1	update --bogus
H2	update extra
H3	update
R1	--nosuchflag
R2	--model
R3	--permission-mode bogus -p hi
R4	--chrome --no-chrome
R5	-r x -c
R6	--session-id not-a-uuid -p hi
R7	--settings badjson
R8	--setting-sources bogus
R9	-p hi
R10	-p --resume 00000000-0000-0000-0000-000000000000 hi
R11	-c -p hi
R12	--tmux -p hi
R13	--fork-session -p hi
R14	--input-format stream-json
R15	--replay-user-messages
R16	--output-format json
R17	--max-turns 0 -p hi
R18	--tools nosuchtool -p hi
EOF
)

while IFS=$'\t' read -r id args; do
  [ -z "$id" ] && continue
  dir="$SCRATCH/$id"
  mkdir -p "$dir"
  export CODENESS_CONFIG_DIR="$dir/cfg" CLAUDE_CONFIG_DIR="$dir/legacy"
  export CODENESS_BASE_URL=http://127.0.0.1:9 ANTHROPIC_BASE_URL=http://127.0.0.1:9
  export CLAUDE_CODE_GIT_BASH_PATH='E:\app\Git\bin\bash.exe'
  unset CODENESS_API_KEY ANTHROPIC_API_KEY ANTHROPIC_AUTH_TOKEN CLAUDE_CODE_OAUTH_TOKEN DOGE_API_KEY
  # shellcheck disable=SC2086
  out=$(cd "$dir" && timeout 15 $BIN $args </dev/null 2>"$dir/err.txt"); rc=$?
  err=$(cat "$dir/err.txt")
  outl=$(printf '%s' "$out" | head -c 400 | tr '\n' '|')
  errl=$(printf '%s' "$err" | head -c 400 | tr '\n' '|')
  nout=$(printf '%s' "$out" | wc -c | tr -d ' ')
  nerr=$(printf '%s' "$err" | wc -c | tr -d ' ')
  printf '%s\t%s\trc=%s\tout=%s\terr=%s\tOUT[%s]\tERR[%s]\n' \
    "$id" "$args" "$rc" "$nout" "$nerr" "$outl" "$errl"
done <<< "$CASES"

rm -rf "$SCRATCH"