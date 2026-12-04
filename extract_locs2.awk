BEGIN { in_w = 0; name = "" }
/^warning:.*never (used|constructed|read)/ {
    in_w = 1
    name = $0
    sub(/^warning: /, "", name)
    # extract item name from backticks
    if (match(name, /`([^`]+)`/, arr)) {
        name = arr[1]
    } else {
        sub(/ .*/, "", name)
    }
    next
}
in_w && /^ *-->/ && cur_file == "" {
    s = $0
    sub(/^ *--> */, "", s)
    n = split(s, a, ":")
    fp = a[1]
    gsub(/\\/, "/", fp)
    sub(/^rust\//, "", fp)
    if (a[2] + 0 > 0) print fp "\t" a[2] "\t" name
    cur_file = fp
    next
}
/^warning:/ { in_w = 0; cur_file = ""; name = "" }
/^$/ { in_w = 0; cur_file = "" }
