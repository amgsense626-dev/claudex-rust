#!/bin/bash
# Classify warnings and insert #[allow(dead_code)] annotations
# Input: /tmp/all_items.tsv (file TAB line TAB itemname)
set -euo pipefail

PARK=/tmp/park_items.tsv
WIRE=/tmp/wire_items.tsv
: > "$PARK"
: > "$WIRE"

# Classify
while IFS=$'\t' read -r file line name; do
    [ -z "$file" ] || [ -z "$line" ] || [ -z "$name" ] && continue

    is_wire=0
    # Check if name contains keywords AND file in core path
    if echo "$name" | grep -qiE '(tool|wire|dispatch|render)'; then
        case "$file" in
            api/*|session/*|tools/*|tty/*|agents/*|api.rs|session.rs|agents.rs)
                is_wire=1 ;;
        esac
    fi

    if [ "$is_wire" = 1 ]; then
        printf '%s\t%s\t%s\n' "$file" "$line" "$name" >> "$WIRE"
    else
        printf '%s\t%s\t%s\n' "$file" "$line" "$name" >> "$PARK"
    fi
done < /tmp/all_items.tsv

echo "PARK: $(wc -l < "$PARK"), WIRE: $(wc -l < "$WIRE")"

# Insert annotations for PARK items (grouped by file, bottom-up)
ALLOW='#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)'
awk -F'\t' '{print $1}' "$PARK" | sort -u | while read -r f; do
    [ -z "$f" ] || [ ! -f "rust/$f" ] && continue

    # Get line numbers for this file, sorted descending
    lines=$(awk -F'\t' -v F="$f" '$1==F{print $2}' "$PARK" | sort -rn -u)
    added=0

    for lineno in $lines; do
        # Check if previous line already has allow(dead_code)
        prev=$((lineno - 1))
        if [ "$prev" -gt 0 ]; then
            prevline=$(sed -n "${prev}p" "rust/$f" 2>/dev/null || echo "")
            if echo "$prevline" | grep -q 'allow(dead_code)'; then
                continue
            fi
        fi

        # Get indentation of target line
        targetline=$(sed -n "${lineno}p" "rust/$f" 2>/dev/null || echo "")
        indent=$(echo "$targetline" | sed 's/^\([[:space:]]*\).*/\1/')

        # Insert annotation above target line using ed
        (
            echo "${lineno}i"
            echo "${indent}${ALLOW}"
            echo "."
            echo "w"
            echo "q"
        ) | ed -s "rust/$f" 2>/dev/null

        added=$((added + 1))
    done

    [ "$added" -gt 0 ] && echo "  +$added annotations: $f"
done

echo "Done. Total PARK annotations inserted."
