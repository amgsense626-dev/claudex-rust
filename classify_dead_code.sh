#!/bin/bash
# Extract all dead_code warning locations from cargo check output
# Input: /tmp/wt1.log (from worktree)
# Output: /tmp/park_items.tsv, /tmp/wire_items.tsv

set -euo pipefail

LOG=/tmp/wt1.log
PARK=/tmp/park_items.tsv
WIRE=/tmp/wire_items.tsv
: > "$PARK"
: > "$WIRE"

park_count=0
wire_count=0

# Extract warning blocks: "warning: ... never used/constructed/read" followed by " --> file:line:col"
# Use awk to pair them
awk '
/^warning:.*never (used|constructed|read)/ {
    if (match($0, /`([^`]+)`/, arr)) {
        name = arr[1]
    } else {
        name = ""
    }
    in_warn = 1
    next
}
in_warn && /^ *-->/ {
    loc = $0
    sub(/^ *--> */, "", loc)
    split(loc, parts, ":")
    file = parts[1]
    line = parts[2]
    # normalize
    gsub(/\\\\/, "/", file)
    sub(/^rust\//, "", file)
    if (file != "" && line != "" && name != "") {
        print file "\t" line "\t" name
    }
    in_warn = 0
    name = ""
}
/^warning:/ { in_warn = 0 }
' "$LOG" | sort -u | while IFS=$'\t' read -r file line name; do
    [ -z "$file" ] && continue

    # Classify: WIRE if name contains tool/wire/dispatch/render AND file is in core path
    is_wire=0
    if echo "$name" | grep -qiE '(tool|wire|dispatch|render)'; then
        case "$file" in
            api/*|session/*|tools/*|tty/*|agents/*|api.rs|session.rs|agents.rs)
                is_wire=1 ;;
        esac
    fi

    if [ "$is_wire" = 1 ]; then
        echo -e "${file}\t${line}\t${name}" >> "$WIRE"
        wire_count=$((wire_count + 1))
    else
        echo -e "${file}\t${line}\t${name}" >> "$PARK"
        park_count=$((park_count + 1))
    fi
done

echo "Classified $((park_count + wire_count)) warnings:"
echo "  PARK: $park_count"
echo "  WIRE: $wire_count"
wc -l "$PARK" "$WIRE"
