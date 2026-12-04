BEGIN { in_w = 0 }
/^warning:.*never (used|constructed|read)/ { in_w = 1; next }
in_w && /^ *-->/ {
    s = $0
    sub(/^ *--> */, "", s)
    n = split(s, a, ":")
    fp = a[1]
    # convert backslashes to forward slashes
    gsub(/\\/, "/", fp)
    # strip leading rust/
    sub(/^rust\//, "", fp)
    if (a[2] + 0 > 0) print fp "\t" a[2]
    in_w = 0
    next
}
/^warning:/ { in_w = 0 }
