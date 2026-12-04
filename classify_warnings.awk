#!/usr/bin/awk -f
# Parse cargo check dead_code warnings into two output files:
#   /tmp/park_items.tsv     filepath TAB lineno TAB itemname TAB kind
#   /tmp/wire_items.tsv     same, for WIRE SUSPECT items
#
# Input: /tmp/wt1.log (cargo check stderr output from worktree)

BEGIN {
    park_file = "/tmp/park_items.tsv"
    wire_file = "/tmp/wire_items.tsv"
    total = 0
    park_count = 0
    wire_count = 0
    # Clear output files
    print "" > park_file
    print "" > wire_file
    close(park_file)
    close(wire_file)
    in_warning = 0
}

# Match warning lines about dead code
/^warning: .* (is never used|is never constructed|is never read|are never used|are never constructed|are never read)/ {
    # Extract item name from backticks
    if (match($0, /`([^`]+)`/, arr)) {
        itemname = arr[1]
    } else {
        itemname = "unknown"
    }
    # Extract kind (first word(s) after "warning: ")
    kind = $0
    sub(/^warning: /, "", kind)
    sub(/ `.*/, "", kind)
    # Normalize "multiple X are never used" -> "multiple"
    if (kind ~ /^multiple/) kind = "multiple"

    in_warning = 1
    cur_itemname = itemname
    cur_kind = kind
    cur_file = ""
    cur_line = 0
    next
}

# Match location line (first --> after a warning)
in_warning && /^ *-->/ && cur_file == "" {
    # --> rust\path\to\file.rs:123:45
    if (match($0, /--> +(.+):([0-9]+):[0-9]+/, arr)) {
        # Normalize backslash to forward slash
        fp = arr[1]
        gsub(/\\/, "/", fp)
        # Strip leading rust/ prefix
        sub(/^rust\//, "", fp)
        cur_file = fp
        cur_line = arr[2]
    }
    next
}

# Reset on empty line or new warning
in_warning && /^$/ {
    if (cur_file != "" && cur_line > 0) {
        classify_and_write()
    }
    in_warning = 0
    next
}

in_warning && /^warning:/ {
    if (cur_file != "" && cur_line > 0) {
        classify_and_write()
    }
    in_warning = 0
    # re-process this line
    if (match($0, /`([^`]+)`/, arr)) {
        itemname = arr[1]
    } else {
        itemname = "unknown"
    }
    kind = $0
    sub(/^warning: /, "", kind)
    sub(/ `.*/, "", kind)
    if (kind ~ /^multiple/) kind = "multiple"
    if ($0 ~ /(is never used|is never constructed|is never read|are never used|are never constructed|are never read)/) {
        in_warning = 1
        cur_itemname = itemname
        cur_kind = kind
        cur_file = ""
        cur_line = 0
    }
    next
}

function classify_and_write(    is_wire) {
    total++
    is_wire = 0

    # Check WIRE SUSPECT: name contains wire keywords AND file is in core path
    if (cur_itemname ~ /(tool|wire|dispatch|render)/ &&
        (cur_file ~ /(^|\/)(api|session|tools|tty|agents)(\/|$)/ )) {
        is_wire = 1
    }

    if (is_wire) {
        print cur_file "\t" cur_line "\t" cur_itemname "\t" cur_kind >> wire_file
        wire_count++
    } else {
        print cur_file "\t" cur_line "\t" cur_itemname "\t" cur_kind >> park_file
        park_count++
    }
}

END {
    # flush last warning if any
    if (in_warning && cur_file != "" && cur_line > 0) {
        classify_and_write()
    }
    print "Total: " total
    print "PARK:  " park_count
    print "WIRE:  " wire_count
}
