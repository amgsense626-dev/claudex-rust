#!/bin/bash
# Scan for undocumented public APIs in Rust code

echo "=== Public API Documentation Coverage Report ==="
echo ""

total_pub=0
documented=0
undocumented=0

# Function to check if a public item has documentation
check_docs() {
    local file="$1"
    local temp_file=$(mktemp)

    # Extract public items and check for doc comments (/// or /** */)
    awk '
    /^\/\/\/|^\/\*\*/ { has_doc = 1 }
    /^pub (fn|struct|enum|trait|type|const|static|mod|use)/ {
        if (has_doc) {
            print "DOCUMENTED: " $0
        } else {
            print "UNDOCUMENTED: " $0
        }
        has_doc = 0
    }
    /^[^\/]/ && !/^pub/ { has_doc = 0 }
    ' "$file" > "$temp_file"

    local doc_count=$(grep -c "^DOCUMENTED:" "$temp_file" || echo 0)
    local undoc_count=$(grep -c "^UNDOCUMENTED:" "$temp_file" || echo 0)
    local total=$((doc_count + undoc_count))

    if [ $total -gt 0 ]; then
        local coverage=$((doc_count * 100 / total))
        echo "$(basename "$file"): $doc_count/$total documented (${coverage}%)"

        if [ $undoc_count -gt 0 ]; then
            echo "  Undocumented items:"
            grep "^UNDOCUMENTED:" "$temp_file" | sed 's/UNDOCUMENTED: /    /' | head -10
            if [ $undoc_count -gt 10 ]; then
                echo "    ... and $((undoc_count - 10)) more"
            fi
        fi
    fi

    echo "$doc_count $undoc_count $total"
    rm -f "$temp_file"
}

# Scan key files first
echo "=== Priority Files ==="
for file in rust/agents.rs rust/api.rs rust/commands.rs; do
    if [ -f "$file" ]; then
        result=$(check_docs "$file")
        counts=$(echo "$result" | tail -1)
        echo "$result" | head -n -1

        doc=$(echo $counts | cut -d' ' -f1)
        undoc=$(echo $counts | cut -d' ' -f2)
        tot=$(echo $counts | cut -d' ' -f3)

        documented=$((documented + doc))
        undocumented=$((undocumented + undoc))
        total_pub=$((total_pub + tot))
        echo ""
    fi
done

echo ""
echo "=== Summary ==="
echo "Total public items scanned: $total_pub"
echo "Documented: $documented"
echo "Undocumented: $undocumented"
if [ $total_pub -gt 0 ]; then
    coverage=$((documented * 100 / total_pub))
    echo "Coverage: ${coverage}%"
fi
