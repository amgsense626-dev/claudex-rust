#!/bin/bash
# Classify warnings and apply #[allow(dead_code)] annotations
# Input: /tmp/all_locs.tsv (file TAB line)
set -euo pipefail

PARK=/tmp/park_items.tsv
WIRE=/tmp/wire_items.tsv
: > "$PARK"
: > "$WIRE"

# Read item names from source lines and classify
while IFS=$'\t' read -r file line; do
    [ -z "$file" ] || [ -z "$line" ] && continue

    # Read source line to extract item name
    srcline=$(sed -n "${line}p" "rust/${file}" 2>/dev/null || echo "")
    [ -z "$srcline" ] && continue

    # Extract name: fn/struct/enum/const/static/type/mod NAME or field NAME:
    name=$(echo "$srcline" | grep -oE '\b(fn|struct|enum|const|static|type|mod|field|variant|method|associated|function)\s+[A-Za-z_][A-Za-z0-9_]*|[A-Za-z_][A-Za-z0-9_]*\s*:' | head -1 | sed 's/^\(fn\|struct\|enum\|const\|static\|type\|mod\|field\|variant\|method\|associated\|function\)\s*//; s/\s*:$//')
    [ -z "$name" ] && name="(line_${line})"

    # Classify: WIRE if name contains keywords AND file in core path
    is_wire=0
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
done < /tmp/all_locs.tsv

park_count=$(wc -l < "$PARK")
wire_count=$(wc -l < "$WIRE")
echo "Classified: PARK=$park_count, WIRE=$wire_count"
