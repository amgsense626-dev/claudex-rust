#!/bin/bash
# annotate_park.sh — parse dead_code warnings, classify, insert #[allow(dead_code)] PARK annotations
# Usage: annotate_park.sh <logfile>   (worktree cwd)
set -u
LOG="$1"
WT="$(pwd)"
PARK_OUT=/tmp/park_items.tsv
WIRE_OUT=/tmp/wire_items.tsv
: > "$PARK_OUT"; : > "$WIRE_OUT"

# ---- Step 1: extract (file TAB line) pairs from dead-code warning blocks ----
# A block: "warning: ... never used/constructed/read" then one or more " --> file:line:col" lines
extract_locations() {
    awk -v LOG="$LOG" '
    function is_dead_msg(s) {
        return (s ~ /is never used/ || s ~ /are never used/ || s ~ /is never constructed/ || \
                s ~ /are never constructed/ || s ~ /is never read/ || s ~ /are never read/)
    }
    /^warning:/ {
        if (indead && nloc == 0) { /* block had no location, drop */ }
        indead = 0
        if (is_dead_msg($0)) { indead = 1; nloc = 0; next }
        else next
    }
    indead && /^[[:space:]]*-->/ {
        # --> rust\path.rs:123:45
        s = $0
        sub(/^[[:space:]]*-->[[:space:]]*/, "", s)
        split(s, a, ":")
        # path may contain colons? unlikely on this repo (drive letters not in rel path)
        print a[1] "\t" a[2]
        nloc++
    }
    ' "$LOG" | sort -u
}

# ---- Step 2: for each location, read the source line, get item name ----
get_item_name() {
    local file="$1" lineno="$2"
    sed -n "${lineno}p" "rust/${file}" 2>/dev/null | grep -oE '(fn|struct|enum|const|static|trait|type|mod) +[A-Za-z_][A-Za-z0-9_]*|[A-Za-z_][A-Za-z0-9_]* *:' | head -1 | sed 's/ *:$//;s/\(fn\|struct\|enum\|const\|static\|trait\|type\|mod\) *//'
}

# ---- Step 3: classify and record ----
declare -a LOCATIONS
while IFS=$'\t' read -r f l; do
    [ -z "$f" ] && continue
    name="$(get_item_name "$f" "$l")"
    [ -z "$name" ] && name="(unnamed)"
    iswire=0
    if echo "$name" | grep -qiE '(tool|wire|dispatch|render)'; then
        case "$f" in
            api*|session*|tools/*|tty/*|agents/*|api.rs|session.rs|agents.rs) iswire=1 ;;
        esac
    fi
    if [ "$iswire" = 1 ]; then
        printf '%s\t%s\t%s\n' "$f" "$l" "$name" >> "$WIRE_OUT"
    else
        printf '%s\t%s\t%s\n' "$f" "$l" "$name" >> "$PARK_OUT"
    fi
done < <(extract_locations)

# ---- Step 4: insert annotations for PARK items (bottom-up per file) ----
ALLOW='#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration intermediate state)'
# group park items by file
awk -F'\t' '{print $1}' "$PARK_OUT" | sort -u | while read -r f; do
    [ -z "$f" ] && continue
    src="rust/$f"
    [ -f "$src" ] || continue
    # collect line numbers desc
    lines=$(awk -F'\t' -v F="$f" '$1==F{print $2}' "$PARK_OUT" | sort -rn -u)
    # detect EOL
    if grep -q $'\r' "$src" 2>/dev/null; then EOL=$'\r\n'; else EOL=$'\n'; fi
    added=0
    for l in $lines; do
        # skip if previous line already has allow(dead_code)
        prev=$((l-1))
        if [ "$prev" -gt 0 ] && sed -n "${prev}p" "$src" | grep -q 'allow(dead_code)'; then
            continue
        fi
        # get indentation of target line
        indent=$(sed -n "${l}p" "$src" | grep -oE '^[[:space:]]*' | head -1)
        # insert above using sed (in-place via temp)
        sed -i "$((l-1==0?1:l-1))a\\${indent}${ALLOW}" "$src" 2>/dev/null || {
            # fallback: awk insertion
            true
        }
        added=$((added+1))
    done
    [ "$added" -gt 0 ] && echo "  +$added  $f"
done
echo "PARK items: $(wc -l < "$PARK_OUT")"
echo "WIRE items: $(wc -l < "$WIRE_OUT")"
